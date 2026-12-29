//! A CSV or JSON file as a source of rows. It is read twice: once to know every column and whether all of it can
//! be read, before anything is changed, and once to import it.

use std::{
    fs::File,
    io::{BufRead as _, BufReader, Read},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::SystemTime,
};

use anyhow::{Context as _, Result, bail, ensure};
use tokio::sync::mpsc;

use super::{
    Batch, Record,
    csv::{CsvReader, detect_delimiter},
    json,
    kind::{Detector, Kind},
};
use crate::db::Row;

const PREVIEW_ROWS: usize = 50;
const BUFFER_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv {
        delimiter: u8,
        header: Header,
    },
    /// An array of objects, or one object per line.
    Json,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Header {
    FirstLine,
    /// The columns are called column_1, column_2 and so on.
    Missing,
}

impl Format {
    /// From the ending of the name and the start of the content.
    pub fn detect(path: &Path) -> Result<Self> {
        let ending = path.extension().unwrap_or_default().to_ascii_lowercase();
        if ["json", "jsonl", "ndjson"].iter().any(|json| ending == *json) {
            return Ok(Self::Json);
        }
        let mut start = Vec::new();
        open(path)?.take(64 * 1024).read_to_end(&mut start)?;
        Ok(Self::Csv { delimiter: detect_delimiter(&start), header: Header::FirstLine })
    }
}

#[derive(Clone, Debug)]
pub struct FileColumn {
    pub name: String,
    pub kind: Kind,
    pub has_null: bool,
}

/// What is in the file.
#[derive(Clone, Debug)]
pub struct Inspection {
    path: PathBuf,
    format: Format,
    size: u64,
    changed: Option<SystemTime>,
    pub columns: Vec<FileColumn>,
    pub preview: Vec<Row>,
    pub records: u64,
}

/// How far reading is, for the screen, and the way to end it.
#[derive(Debug, Default)]
pub struct Progress {
    pub bytes_read: AtomicU64,
    pub is_stopped: AtomicBool,
}

impl Progress {
    pub fn stop(&self) {
        self.is_stopped.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.is_stopped.load(Ordering::Relaxed)
    }
}

/// Counts what passes through.
struct Counted<'a, Input> {
    input: Input,
    progress: &'a Progress,
}

impl<Input: Read> Read for Counted<'_, Input> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.progress.is_stopped() {
            return Err(std::io::Error::other(tr!("Stopped")));
        }
        let read = self.input.read(buffer)?;
        self.progress.bytes_read.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }
}

/// Reads all of the file with little memory. Blocks, so it needs a thread of its own.
pub fn inspect(path: &Path, format: Format, progress: &Progress) -> Result<Inspection> {
    let metadata = path.metadata().with_context(|| said!("Could not read %{path}", path = path.display()))?;
    let mut names: Vec<String> = Vec::new();
    let mut detectors: Vec<Detector> = Vec::new();
    let mut preview: Vec<Row> = Vec::new();
    let mut records = 0;
    progress.bytes_read.store(0, Ordering::Relaxed);
    match format {
        Format::Csv { delimiter, header } => {
            let mut reader = csv_reader(path, delimiter, progress)?;
            let mut next = reader.next_record()?;
            let Some(first) = &next else { bail!(said!("The file is empty")) };
            names = (1..=first.values.len()).map(|number| format!("column_{number}")).collect();
            reader.keeps_empty_lines = names.len() == 1;
            if header == Header::FirstLine {
                for (name, title) in names.iter_mut().zip(&first.values) {
                    if let Some(title) = title.as_deref().map(str::trim).filter(|title| !title.is_empty()) {
                        *name = title.to_owned();
                    }
                }
                next = reader.next_record()?;
            }
            detectors.resize_with(names.len(), Detector::default);
            while let Some(record) = next {
                records += 1;
                // A row with another number of values is refused later and says nothing about the columns.
                if record.values.len() == names.len() {
                    detectors
                        .iter_mut()
                        .zip(&record.values)
                        .for_each(|(one, value)| one.see(value.as_deref()));
                }
                if preview.len() < PREVIEW_ROWS {
                    preview.push(record.values);
                }
                next = reader.next_record()?;
            }
        }
        Format::Json => json::read_objects(counted(path, progress)?, |_, object| {
            records += 1;
            let mut row: Row = vec![None; names.len()];
            for (name, value) in object {
                let index = names.iter().position(|known| *known == name).unwrap_or_else(|| {
                    names.push(name);
                    let mut detector = Detector::default();
                    // The objects before this one did not have the field.
                    detector.has_null = records > 1;
                    detectors.push(detector);
                    row.push(None);
                    names.len() - 1
                });
                row[index] = value;
            }
            detectors.iter_mut().zip(&row).for_each(|(one, value)| one.see(value.as_deref()));
            if preview.len() < PREVIEW_ROWS {
                preview.push(row);
            }
            Ok(ControlFlow::Continue(()))
        })?,
    }
    make_unique(&mut names);
    let width = names.len();
    if format == Format::Json {
        preview.iter_mut().for_each(|row| row.resize(width, None));
    }
    let columns = names.into_iter().zip(&detectors);
    Ok(Inspection {
        path: path.to_owned(),
        format,
        size: metadata.len(),
        changed: metadata.modified().ok(),
        columns: columns
            .map(|(name, detector)| FileColumn { name, kind: detector.kind(), has_null: detector.has_null })
            .collect(),
        preview,
        records,
    })
}

impl Inspection {
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Sends the values of the chosen columns in this order. Blocks, so it needs a thread of its own.
    pub fn read(&self, chosen: &[usize], progress: &Progress, output: &mpsc::Sender<Result<Batch>>) {
        let mut batch = Batch::default();
        let mut send = |record: Record| -> Result<ControlFlow<()>> {
            batch.push(record);
            if !batch.is_full() {
                return Ok(ControlFlow::Continue(()));
            }
            // Closed when the import ended early, and then nobody needs the rest.
            let is_closed = output.blocking_send(Ok(std::mem::take(&mut batch))).is_err();
            Ok(if is_closed { ControlFlow::Break(()) } else { ControlFlow::Continue(()) })
        };
        let last = match self.read_all(chosen, progress, &mut send) {
            Ok(()) => Ok(batch),
            Err(error) => Err(error),
        };
        // The same here.
        _ = output.blocking_send(last);
    }

    fn read_all(
        &self,
        chosen: &[usize],
        progress: &Progress,
        send: &mut dyn FnMut(Record) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        let metadata = self
            .path
            .metadata()
            .with_context(|| said!("Could not read %{path}", path = self.path.display()))?;
        let is_same = metadata.len() == self.size && metadata.modified().ok() == self.changed;
        ensure!(is_same, said!("The file changed since it was looked at. Choose it again"));
        progress.bytes_read.store(0, Ordering::Relaxed);
        match self.format {
            Format::Csv { delimiter, header } => {
                let mut reader = csv_reader(&self.path, delimiter, progress)?;
                reader.keeps_empty_lines = self.columns.len() == 1;
                if header == Header::FirstLine {
                    reader.next_record()?;
                }
                while let Some(record) = reader.next_record()? {
                    // A row that does not fit goes on as it is, and is refused with its number of values.
                    let record = if record.values.len() == self.columns.len() {
                        choose(record, chosen)
                    } else {
                        let mut values = record.values;
                        if values.len() == chosen.len() {
                            values.push(None);
                        }
                        Record { line: record.line, values }
                    };
                    if send(record)?.is_break() {
                        return Ok(());
                    }
                }
                Ok(())
            }
            Format::Json => {
                let names: Vec<String> = self.columns.iter().map(|column| column.name.clone()).collect();
                json::read_objects(counted(&self.path, progress)?, |line, object| {
                    let values = json::arrange(object, &names)?;
                    send(choose(Record { line, values }, chosen))
                })
            }
        }
    }
}

fn choose(record: Record, chosen: &[usize]) -> Record {
    let mut values = record.values;
    let is_everything =
        chosen.len() == values.len() && chosen.iter().enumerate().all(|(at, index)| at == *index);
    if !is_everything {
        values = chosen.iter().map(|index| values[*index].clone()).collect();
    }
    Record { line: record.line, values }
}

fn open(path: &Path) -> Result<File> {
    File::open(path).with_context(|| said!("Could not open %{path}", path = path.display()))
}

fn counted<'a>(path: &Path, progress: &'a Progress) -> Result<BufReader<Counted<'a, File>>> {
    Ok(BufReader::with_capacity(BUFFER_BYTES, Counted { input: open(path)?, progress }))
}

fn csv_reader<'a>(
    path: &Path,
    delimiter: u8,
    progress: &'a Progress,
) -> Result<CsvReader<BufReader<Counted<'a, File>>>> {
    let mut input = counted(path, progress)?;
    // Excel writes this mark at the start.
    if input.fill_buf()?.starts_with(b"\xef\xbb\xbf") {
        input.consume(3);
    }
    Ok(CsvReader::new(input, delimiter))
}

fn make_unique(names: &mut [String]) {
    for index in 1..names.len() {
        let original = names[index].clone();
        let mut number = 2;
        while names[..index].iter().any(|earlier| earlier.eq_ignore_ascii_case(&names[index])) {
            names[index] = format!("{original}_{number}");
            number += 1;
        }
    }
}
