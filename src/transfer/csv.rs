//! Reads CSV one record at a time. Unlike most readers it keeps an empty field, which is NULL, apart from `""`,
//! which is an empty text. `export` writes them that way, and so does PostgreSQL.

use std::io::BufRead;

use anyhow::{Result, bail};

use super::Record;
use crate::db::Row;

/// A quote that never closes would otherwise read the rest of the file into memory.
const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;

pub struct CsvReader<Input> {
    input: Input,
    delimiter: u8,
    /// Of the next byte, counted from 1.
    line: u64,
    peeked: Option<u8>,
    /// With a single column an empty line is a row, and its value is NULL.
    pub keeps_empty_lines: bool,
}

impl<Input: BufRead> CsvReader<Input> {
    pub fn new(input: Input, delimiter: u8) -> Self {
        Self { input, delimiter, line: 1, peeked: None, keeps_empty_lines: false }
    }

    /// None at the end of the file.
    pub fn next_record(&mut self) -> Result<Option<Record>> {
        loop {
            let first_line = self.line;
            let Some(fields) = self.next_fields()? else { return Ok(None) };
            let is_empty_line = matches!(fields.as_slice(), [None]);
            if !is_empty_line || self.keeps_empty_lines {
                return Ok(Some(Record { line: first_line, values: fields }));
            }
        }
    }

    fn next_fields(&mut self) -> Result<Option<Row>> {
        let first_line = self.line;
        let mut fields = Row::new();
        let mut field = Vec::new();
        let mut was_quoted = false;
        let mut record_bytes = 0;
        let mut is_at_start = true;
        loop {
            let Some(byte) = self.next_byte()? else {
                if is_at_start {
                    return Ok(None);
                }
                fields.push(finish_field(&mut field, was_quoted, first_line)?);
                return Ok(Some(fields));
            };
            is_at_start = false;
            record_bytes += 1;
            match byte {
                b'"' if field.is_empty() && !was_quoted => {
                    was_quoted = true;
                    self.read_quoted(&mut field, first_line)?;
                    record_bytes += field.len();
                }
                b'\r' if self.peek()? == Some(b'\n') => {}
                b'\n' => {
                    fields.push(finish_field(&mut field, was_quoted, first_line)?);
                    return Ok(Some(fields));
                }
                byte if byte == self.delimiter => {
                    fields.push(finish_field(&mut field, was_quoted, first_line)?);
                    was_quoted = false;
                }
                byte => field.push(byte),
            }
            if record_bytes > MAX_RECORD_BYTES {
                bail!(said!("Line %{first_line} is too long", first_line));
            }
        }
    }

    /// Up to the closing quote. Two quotes stand for one.
    fn read_quoted(&mut self, field: &mut Vec<u8>, first_line: u64) -> Result<()> {
        loop {
            match self.next_byte()? {
                Some(b'"') if self.peek()? == Some(b'"') => {
                    self.next_byte()?;
                    field.push(b'"');
                }
                Some(b'"') => return Ok(()),
                Some(byte) => field.push(byte),
                None => bail!(said!(
                    "The quote opened in the record at line %{first_line} is never closed",
                    first_line
                )),
            }
            if field.len() > MAX_RECORD_BYTES {
                bail!(said!(
                    "The record at line %{first_line} is too long. A quote may be missing there",
                    first_line
                ));
            }
        }
    }

    fn next_byte(&mut self) -> Result<Option<u8>> {
        let byte = self.peek()?;
        self.peeked = None;
        if byte == Some(b'\n') {
            self.line += 1;
        }
        Ok(byte)
    }

    fn peek(&mut self) -> Result<Option<u8>> {
        if self.peeked.is_none() {
            self.peeked = self.input.fill_buf()?.first().copied();
            if self.peeked.is_some() {
                self.input.consume(1);
            }
        }
        Ok(self.peeked)
    }
}

fn finish_field(field: &mut Vec<u8>, was_quoted: bool, line: u64) -> Result<Option<String>> {
    if field.is_empty() && !was_quoted {
        return Ok(None);
    }
    match String::from_utf8(std::mem::take(field)) {
        Ok(text) => Ok(Some(text)),
        Err(_) => {
            bail!(said!("Line %{line} is not UTF-8. Save the file as UTF-8 and try again", line))
        }
    }
}

/// The separator that splits the first line into the most fields.
pub fn detect_delimiter(first_bytes: &[u8]) -> u8 {
    let mut is_quoted = false;
    let mut counts = [(b',', 0), (b';', 0), (b'\t', 0), (b'|', 0)];
    for byte in first_bytes {
        match byte {
            b'"' => is_quoted = !is_quoted,
            b'\n' if !is_quoted => break,
            _ if is_quoted => {}
            byte => {
                for (delimiter, count) in &mut counts {
                    *count += usize::from(byte == delimiter);
                }
            }
        }
    }
    // The last of equal ones wins, so the comma is looked at last.
    counts.iter().rev().max_by_key(|(_, count)| *count).map_or(b',', |(delimiter, _)| *delimiter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Vec<Record>> {
        let mut reader = CsvReader::new(text.as_bytes(), b',');
        let mut records = Vec::new();
        while let Some(record) = reader.next_record()? {
            records.push(record);
        }
        Ok(records)
    }

    fn some(text: &str) -> Option<String> {
        Some(text.to_owned())
    }

    #[test]
    fn keeps_null_apart_from_empty_and_counts_lines() {
        let records = read("a,,\"\"\r\n\n\"two\nlines \"\"x\"\"\",\"c,d\",e").unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!((records[0].line, &records[0].values), (1, &vec![some("a"), None, some("")]));
        let second = vec![some("two\nlines \"x\""), some("c,d"), some("e")];
        assert_eq!((records[1].line, &records[1].values), (3, &second));
    }

    #[test]
    fn an_open_quote_is_an_error_and_not_a_long_value() {
        assert!(read("a,\"b\nc,d\n").unwrap_err().to_string().contains("line 1"));
    }

    #[test]
    fn finds_the_delimiter_outside_quotes() {
        assert_eq!(detect_delimiter(b"\"a,b,c\";d\n1,2,3,4"), b';');
        assert_eq!(detect_delimiter(b"one column\n"), b',');
        assert_eq!(detect_delimiter(b"a\tb\n"), b'\t');
    }
}
