//! The smallest workbook that Excel, Numbers and LibreOffice open: one sheet in a ZIP archive.
//!
//! The cells are written while they come, so a large table never has to fit into memory.

use std::{
    fmt::Write as _,
    fs::File,
    io::{BufWriter, Seek as _, SeekFrom, Write as _},
};

use anyhow::{Context as _, Result, bail, ensure};
use flate2::{Compression, Crc, write::DeflateEncoder};

use crate::db::{Column, Row};

/// Excel calls a file damaged that has more, so the export fails instead.
const MAX_ROWS: u64 = 1_048_576;
const MAX_CELL_LENGTH: usize = 32_767;
/// Excel keeps no more digits of a number.
const MAX_DIGITS: usize = 15;
/// A little less than the largest number that Excel knows.
const MAX_NUMBER: f64 = 1e307;
const BUFFER: usize = 64 * 1024;

const SHEET_NAME: &str = "xl/worksheets/sheet1.xml";
const SHEET_START: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#;
const SHEET_END: &str = "</sheetData></worksheet>";
const OTHER_FILES: [(&str, &str); 4] = [
    (
        "[Content_Types].xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
    ),
    (
        "_rels/.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
    ),
    (
        "xl/workbook.xml",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Rows" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
    ),
    (
        "xl/_rels/workbook.xml.rels",
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
    ),
];

type Output = BufWriter<File>;

pub struct Workbook {
    /// Everything before the sheet.
    entries: Vec<Entry>,
    sheet_offset: u64,
    sheet_checksum: Crc,
    compressed: DeflateEncoder<Vec<u8>>,
    /// Already in the file.
    compressed_size: u64,
    rows: u64,
}

/// A file in the archive.
struct Entry {
    name: &'static str,
    offset: u64,
    checksum: u32,
    compressed_size: u64,
    size: u64,
    is_deflated: bool,
}

impl Workbook {
    pub fn start(output: &mut Output, columns: &[Column]) -> Result<Self> {
        let mut entries = Vec::new();
        for (name, content) in OTHER_FILES {
            let mut checksum = Crc::new();
            checksum.update(content.as_bytes());
            let size = content.len() as u64;
            let entry = Entry {
                name,
                offset: output.stream_position()?,
                checksum: checksum.sum(),
                compressed_size: size,
                size,
                is_deflated: false,
            };
            entry.write_header(output)?;
            output.write_all(content.as_bytes())?;
            entries.push(entry);
        }
        let mut workbook = Self {
            entries,
            sheet_offset: output.stream_position()?,
            sheet_checksum: Crc::new(),
            compressed: DeflateEncoder::new(Vec::new(), Compression::default()),
            compressed_size: 0,
            rows: 0,
        };
        // Written again at the end, when the sizes are known.
        workbook.sheet_entry().write_header(output)?;
        workbook.append(output, SHEET_START)?;
        let mut names = String::from("<row>");
        for column in columns {
            push_text_cell(&mut names, &column.name)?;
        }
        names.push_str("</row>");
        workbook.rows = 1;
        workbook.append(output, &names)?;
        Ok(workbook)
    }

    pub fn write(&mut self, output: &mut Output, columns: &[Column], row: &Row) -> Result<()> {
        ensure!(
            self.rows < MAX_ROWS,
            said!("Excel holds %{most} rows in a sheet at most. Export as CSV instead", most = MAX_ROWS)
        );
        let mut cells = String::from("<row>");
        for (column, value) in columns.iter().zip(row) {
            match value {
                None => cells.push_str("<c/>"),
                Some(value) if column.is_numeric && keeps_its_digits(value) => {
                    write!(cells, "<c><v>{value}</v></c>")?;
                }
                Some(value) => push_text_cell(&mut cells, value)?,
            }
        }
        cells.push_str("</row>");
        self.rows += 1;
        self.append(output, &cells)
    }

    pub fn finish(mut self, output: &mut Output) -> Result<()> {
        self.append(output, SHEET_END)?;
        self.compressed.try_finish()?;
        self.pass_on(output)?;
        let sheet = self.sheet_entry();
        self.entries.push(sheet);

        let directory_offset = output.stream_position()?;
        output.seek(SeekFrom::Start(self.sheet_offset))?;
        self.entries.last().context("The sheet is an entry")?.write_header(output)?;
        output.seek(SeekFrom::Start(directory_offset))?;
        for entry in &self.entries {
            entry.write_directory(output)?;
        }
        let directory_size = output.stream_position()? - directory_offset;
        let count = self.entries.len() as u16;
        output.write_all(b"PK\x05\x06\0\0\0\0")?;
        output.write_all(&count.to_le_bytes())?;
        output.write_all(&count.to_le_bytes())?;
        output.write_all(&small(directory_size)?)?;
        output.write_all(&small(directory_offset)?)?;
        output.write_all(&[0, 0])?;
        Ok(())
    }

    fn append(&mut self, output: &mut Output, text: &str) -> Result<()> {
        self.sheet_checksum.update(text.as_bytes());
        self.compressed.write_all(text.as_bytes())?;
        if self.compressed.get_ref().len() > BUFFER {
            self.pass_on(output)?;
        }
        Ok(())
    }

    fn pass_on(&mut self, output: &mut Output) -> Result<()> {
        let buffer = self.compressed.get_mut();
        output.write_all(buffer)?;
        self.compressed_size += buffer.len() as u64;
        buffer.clear();
        Ok(())
    }

    fn sheet_entry(&self) -> Entry {
        Entry {
            name: SHEET_NAME,
            offset: self.sheet_offset,
            checksum: self.sheet_checksum.sum(),
            compressed_size: self.compressed_size,
            size: self.compressed.total_in(),
            is_deflated: true,
        }
    }
}

impl Entry {
    /// Stands before the content.
    fn write_header(&self, output: &mut Output) -> Result<()> {
        output.write_all(b"PK\x03\x04")?;
        self.write_description(output)?;
        output.write_all(self.name.as_bytes())?;
        Ok(())
    }

    /// Stands at the end of the archive and points back to the content.
    fn write_directory(&self, output: &mut Output) -> Result<()> {
        const VERSION: u16 = 20;
        output.write_all(b"PK\x01\x02")?;
        output.write_all(&VERSION.to_le_bytes())?;
        self.write_description(output)?;
        // No comment, the first disk, and no attributes.
        output.write_all(&[0; 10])?;
        output.write_all(&small(self.offset)?)?;
        output.write_all(self.name.as_bytes())?;
        Ok(())
    }

    /// The part that both have in common.
    fn write_description(&self, output: &mut Output) -> Result<()> {
        const VERSION: u16 = 20;
        const DEFLATED: u16 = 8;
        /// The first of January 1980, which is where the dates of ZIP begin.
        const DATE: u16 = 0x21;
        let method = if self.is_deflated { DEFLATED } else { 0 };
        for number in [VERSION, 0, method, 0, DATE] {
            output.write_all(&number.to_le_bytes())?;
        }
        output.write_all(&self.checksum.to_le_bytes())?;
        output.write_all(&small(self.compressed_size)?)?;
        output.write_all(&small(self.size)?)?;
        output.write_all(&(self.name.len() as u16).to_le_bytes())?;
        output.write_all(&[0, 0])?;
        Ok(())
    }
}

/// shortcut: an archive has no more than 4 GB, upgrade to ZIP64 when a sheet with fewer than a million rows is larger.
fn small(number: u64) -> Result<[u8; 4]> {
    let number =
        u32::try_from(number).context(said!("The rows are too large for Excel. Export as CSV instead"))?;
    Ok(number.to_le_bytes())
}

/// Text never becomes a formula in a cell of this kind.
fn push_text_cell(cells: &mut String, text: &str) -> Result<()> {
    if text.encode_utf16().count() > MAX_CELL_LENGTH {
        bail!(said!(
            "A value is longer than the %{most} characters that Excel allows. Export as CSV instead",
            most = MAX_CELL_LENGTH
        ));
    }
    cells.push_str(r#"<c t="inlineStr"><is><t xml:space="preserve">"#);
    for (index, character) in text.char_indices() {
        match character {
            '&' => cells.push_str("&amp;"),
            '<' => cells.push_str("&lt;"),
            '>' => cells.push_str("&gt;"),
            '\t' | '\n' => cells.push(character),
            // XML cannot hold these, and Excel reads them in this form.
            '\0'..'\u{20}' | '\u{fffe}' | '\u{ffff}' => write!(cells, "_x{:04X}_", character as u32)?,
            '_' if looks_escaped(&text[index..]) => cells.push_str("_x005F_"),
            _ => cells.push(character),
        }
    }
    cells.push_str("</t></is></c>");
    Ok(())
}

/// Text that Excel would take for such a form, as in "_x000D_".
fn looks_escaped(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 7
        && bytes.starts_with(b"_x")
        && bytes[2..6].iter().all(u8::is_ascii_hexdigit)
        && bytes[6] == b'_'
}

/// A longer number would come back as another one, so it is written as text.
fn keeps_its_digits(value: &str) -> bool {
    let digits = value.split(['e', 'E']).next().unwrap_or_default();
    let digits = digits.bytes().filter(u8::is_ascii_digit).skip_while(|digit| *digit == b'0').count();
    let fits = value.parse::<f64>().is_ok_and(|number| number.abs() < MAX_NUMBER);
    digits <= MAX_DIGITS && fits && super::is_json_number(value)
}
