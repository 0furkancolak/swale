//! Writes rows to CSV, JSON, Markdown and Excel files.
//!
//! CSV follows RFC 4180, with the column names in the first line. NULL is an empty field and an empty string is
//! `""`, as PostgreSQL's COPY writes and reads them. Most other programs read both as empty, so JSON is the format
//! that keeps them apart everywhere.
//!
//! Values that start with `=`, `+`, `-` or `@` are written as they are, although a spreadsheet may run them as a
//! formula. The usual protection puts a `'` in front, which changes negative numbers and phone numbers for every
//! other program that reads the file, and an export must give back what the database holds.
//!
//! In JSON every row is an object. Numbers of numeric columns are numbers with all their digits, everything else
//! is a string.
//!
//! In Excel NULL is an empty cell, and a number that Excel would round is text. Markdown is for reading: NULL is that
//! word, and a line break is `<br>`.

mod xlsx;

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use xlsx::Workbook;

use crate::db::{Column, Position, QueryResult, Row, Selection, Server, Table, ValueLength};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    /// One object per line.
    JsonLines,
    /// One array with an object per row.
    JsonArray,
    Markdown,
    Excel,
}

#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    /// Replaced when it exists, but only once every row is written.
    pub path: &'a Path,
    pub format: Format,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Finished {
        rows: u64,
    },
    /// Nothing was left behind.
    Stopped,
}

/// Shared with a running export, to follow it and to end it.
#[derive(Default)]
pub struct Progress {
    rows: AtomicU64,
    is_stopped: AtomicBool,
}

impl Progress {
    /// Written so far.
    pub fn rows(&self) -> u64 {
        self.rows.load(Ordering::Relaxed)
    }

    /// Ends the export after the current page. `Server::cancel` right after this also ends the page.
    pub fn stop(&self) {
        self.is_stopped.store(true, Ordering::Relaxed);
    }
}

/// Writes whole values, whatever the selection says, and keeps one page in memory at a time.
///
/// shortcut: every page is a query of its own, so rows that change meanwhile can be missed or repeated, and a
/// sorted or keyless table is reread for each page. Upgrade to one streamed query when large sorted exports are
/// too slow.
pub async fn export_table(
    server: &Server,
    table: &Table,
    selection: &Selection,
    target: Target<'_>,
    progress: &Progress,
) -> Result<Outcome> {
    let selection = Selection { value_length: ValueLength::Whole, ..selection.clone() };
    let mut writer = RowWriter::create(target, &table.columns)?;
    let mut position = Some(Position::Start);
    while let Some(current) = position {
        let page = server.page(table, &selection, &current).await;
        if progress.is_stopped.load(Ordering::Relaxed) {
            return Ok(Outcome::Stopped);
        }
        let page = page?;
        for row in &page.rows {
            writer.write(row)?;
        }
        progress.rows.store(writer.rows, Ordering::Relaxed);
        position = page.next;
    }
    writer.finish()
}

/// Writes the rows that the result holds. When its `is_cut` is set, the server had more.
pub fn export_result(result: &QueryResult, target: Target) -> Result<Outcome> {
    let mut writer = RowWriter::create(target, &result.columns)?;
    for row in &result.rows {
        writer.write(row)?;
    }
    writer.finish()
}

struct RowWriter {
    file: PartFile,
    format: Format,
    columns: Vec<Column>,
    /// Only for Excel.
    workbook: Option<Workbook>,
    rows: u64,
}

impl RowWriter {
    fn create(target: Target, columns: &[Column]) -> Result<Self> {
        let mut file = PartFile::create(target.path)?;
        let mut columns = columns.to_vec();
        let mut workbook = None;
        match target.format {
            Format::Csv => {
                let names: Row = columns.iter().map(|column| Some(column.name.clone())).collect();
                write_csv_line(&mut file.content, &names)?;
            }
            Format::JsonLines => make_names_unique(&mut columns),
            Format::JsonArray => {
                make_names_unique(&mut columns);
                file.content.write_all(b"[\n")?;
            }
            Format::Markdown => write_markdown_head(&mut file.content, &columns)?,
            Format::Excel => workbook = Some(Workbook::start(&mut file.content, &columns)?),
        }
        Ok(Self { file, format: target.format, columns, workbook, rows: 0 })
    }

    fn write(&mut self, row: &Row) -> Result<()> {
        let output = &mut self.file.content;
        match self.format {
            Format::Csv => write_csv_line(output, row)?,
            Format::JsonLines => {
                write_json_object(output, &self.columns, row)?;
                output.write_all(b"\n")?;
            }
            Format::JsonArray => {
                if self.rows > 0 {
                    output.write_all(b",\n")?;
                }
                write_json_object(output, &self.columns, row)?;
            }
            Format::Markdown => write_markdown_line(output, row.iter().map(Option::as_deref))?,
            Format::Excel => {
                let workbook = self.workbook.as_mut().context(said!("The workbook was not started"))?;
                workbook.write(output, &self.columns, row)?;
            }
        }
        self.rows += 1;
        Ok(())
    }

    fn finish(mut self) -> Result<Outcome> {
        if self.format == Format::JsonArray {
            self.file.content.write_all(b"\n]\n")?;
        }
        if let Some(workbook) = self.workbook.take() {
            workbook.finish(&mut self.file.content)?;
        }
        self.file.move_into_place()?;
        Ok(Outcome::Finished { rows: self.rows })
    }
}

/// A file next to the final one, deleted again unless it is moved into place.
struct PartFile {
    path: PathBuf,
    final_path: PathBuf,
    content: BufWriter<File>,
}

impl PartFile {
    fn create(final_path: &Path) -> Result<Self> {
        let name = final_path.file_name().context(said!("The export has no file name"))?;
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut part_name = OsString::from(".");
        part_name.push(name);
        part_name.push(format!(".{:x}.part", since_epoch.as_nanos()));
        let path = final_path.with_file_name(part_name);
        let file = File::create_new(&path)
            .with_context(|| said!("Could not create %{path}", path = path.display()))?;
        Ok(Self { path, final_path: final_path.to_owned(), content: BufWriter::new(file) })
    }

    fn move_into_place(&mut self) -> Result<()> {
        let could_not_save = || tr!("Could not save %{final_path}", final_path = self.final_path.display());
        self.content.flush().with_context(could_not_save)?;
        self.content.get_ref().sync_all().with_context(could_not_save)?;
        fs::rename(&self.path, &self.final_path).with_context(could_not_save)
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        // Fails when the file was moved into place, which is what should happen.
        _ = fs::remove_file(&self.path);
    }
}

pub fn write_csv_line(output: &mut impl Write, row: &Row) -> Result<()> {
    for (index, value) in row.iter().enumerate() {
        if index > 0 {
            output.write_all(b",")?;
        }
        let Some(value) = value else { continue };
        if value.is_empty() || value.contains([',', '"', '\r', '\n']) {
            write!(output, "\"{}\"", value.replace('"', "\"\""))?;
        } else {
            output.write_all(value.as_bytes())?;
        }
    }
    output.write_all(b"\r\n")?;
    Ok(())
}

fn write_markdown_head(output: &mut impl Write, columns: &[Column]) -> Result<()> {
    write_markdown_line(output, columns.iter().map(|column| Some(column.name.as_str())))?;
    for column in columns {
        // Numbers stand on the right.
        output.write_all(if column.is_numeric { b"| ---: " } else { b"| --- " })?;
    }
    output.write_all(b"|\n")?;
    Ok(())
}

fn write_markdown_line<'a>(
    output: &mut impl Write,
    values: impl Iterator<Item = Option<&'a str>>,
) -> Result<()> {
    for value in values {
        output.write_all(b"| ")?;
        let mut characters = value.unwrap_or("NULL").chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '\\' | '|' => write!(output, "\\{character}")?,
                // Would be left out as an unknown tag.
                '<' => output.write_all(b"&lt;")?,
                '\r' if characters.peek() == Some(&'\n') => {}
                '\r' | '\n' => output.write_all(b"<br>")?,
                _ => write!(output, "{character}")?,
            }
        }
        output.write_all(b" ")?;
    }
    output.write_all(b"|\n")?;
    Ok(())
}

pub fn write_json_object(output: &mut impl Write, columns: &[Column], row: &Row) -> Result<()> {
    output.write_all(b"{")?;
    for (index, (column, value)) in columns.iter().zip(row).enumerate() {
        if index > 0 {
            output.write_all(b",")?;
        }
        serde_json::to_writer(&mut *output, &column.name)?;
        output.write_all(b":")?;
        match value {
            None => output.write_all(b"null")?,
            // The text itself keeps the digits that a parsed number would lose.
            Some(value) if column.is_numeric && is_json_number(value) => {
                output.write_all(value.as_bytes())?
            }
            Some(value) => serde_json::to_writer(&mut *output, value)?,
        }
    }
    output.write_all(b"}")?;
    Ok(())
}

/// False for NaN, Infinity, leading zeros and amounts with a currency sign.
pub fn is_json_number(text: &str) -> bool {
    serde_json::from_str::<serde_json::Number>(text).is_ok()
}

/// A query can return two columns called `id`, and most programs keep only one of two equal names in an object.
fn make_names_unique(columns: &mut [Column]) {
    for index in 1..columns.len() {
        let (earlier, rest) = columns.split_at_mut(index);
        let column = &mut rest[0];
        let original = column.name.clone();
        let mut number = 2;
        while earlier.iter().any(|other| other.name == column.name) {
            column.name = format!("{original}_{number}");
            number += 1;
        }
    }
}
