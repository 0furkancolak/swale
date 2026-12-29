//! Splits a `.sql` file into statements without reading all of it into memory.

use std::io::BufRead;

use anyhow::{Result, bail};

use crate::db::Engine;

/// A dump can hold a very long INSERT. More than this is a missing quote.
const MAX_STATEMENT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Statement {
    /// Where it starts, counted from 1.
    pub line: u64,
    pub text: String,
}

/// What the bytes being read belong to.
enum Inside {
    Code,
    /// Up to this byte. Two of them stand for one, which needs no care: the text just opens again.
    Quotes {
        end: u8,
        has_backslash_escapes: bool,
    },
    LineComment,
    BlockComment {
        depth: usize,
    },
    /// PostgreSQL's `$tag$ ... $tag$`, with the dollars.
    DollarQuotes {
        tag: Vec<u8>,
    },
}

pub struct ScriptReader<Input> {
    input: Input,
    engine: Engine,
    line: u64,
    /// The mysql client's `DELIMITER` changes it, so that a routine can hold semicolons.
    delimiter: Vec<u8>,
    /// Read but not yet part of a statement.
    rest: Vec<u8>,
    pub bytes_read: u64,
}

impl<Input: BufRead> ScriptReader<Input> {
    pub fn new(input: Input, engine: Engine) -> Self {
        Self { input, engine, line: 1, delimiter: b";".to_vec(), rest: Vec::new(), bytes_read: 0 }
    }

    /// None at the end of the file.
    pub fn next_statement(&mut self) -> Result<Option<Statement>> {
        let mut text = Vec::new();
        let mut inside = Inside::Code;
        let mut has_code = false;
        let mut start_line = self.line;
        loop {
            let mut line = std::mem::take(&mut self.rest);
            if line.is_empty() {
                let read = self.input.read_until(b'\n', &mut line)?;
                self.bytes_read += read as u64;
                if read == 0 {
                    return self.finish(text, start_line, has_code, &inside);
                }
            }
            if !has_code && matches!(inside, Inside::Code) {
                if self.engine == Engine::MySql && self.read_delimiter_command(&line) {
                    self.line += 1;
                    continue;
                }
                if line.starts_with(b"\\") {
                    self.check_client_command(&line)?;
                    self.line += 1;
                    continue;
                }
            }
            let mut position = 0;
            while position < line.len() {
                if matches!(inside, Inside::Code) && line[position..].starts_with(&self.delimiter) {
                    self.rest = line[position + self.delimiter.len()..].to_vec();
                    if has_code {
                        text.extend_from_slice(&line[..position]);
                        return Ok(Some(Statement { line: start_line, text: decode(text, start_line)? }));
                    }
                    // An empty statement. Its comments go with it.
                    text.clear();
                    line = std::mem::take(&mut self.rest);
                    position = 0;
                    continue;
                }
                let is_code = matches!(inside, Inside::Code);
                let length = self.step(&mut inside, &line, position);
                let opened_comment = matches!(inside, Inside::LineComment | Inside::BlockComment { .. });
                let is_executed_comment = line[position..].starts_with(b"/*!");
                if is_code && !has_code && !line[position].is_ascii_whitespace() {
                    if !opened_comment || is_executed_comment {
                        has_code = true;
                        start_line = self.line;
                    }
                }
                position += length;
            }
            if line.ends_with(b"\n") {
                self.line += 1;
                if matches!(inside, Inside::LineComment) {
                    inside = Inside::Code;
                }
            }
            text.extend_from_slice(&line);
            if text.len() > MAX_STATEMENT_BYTES {
                bail!(said!(
                    "The statement at line %{start_line} is too long. A quote may be missing there",
                    start_line
                ));
            }
        }
    }

    /// The next line of the rows that follow a `COPY ... FROM stdin` in a dump. None after the last one.
    pub fn next_copy_line(&mut self) -> Result<Option<Vec<u8>>> {
        // What is left of the line with the statement itself.
        if !self.rest.is_empty() {
            self.rest.clear();
            self.line += 1;
        }
        let mut line = Vec::new();
        let read = self.input.read_until(b'\n', &mut line)?;
        self.bytes_read += read as u64;
        self.line += 1;
        if read == 0 {
            bail!(said!("The file ends in the middle of the rows of a table"));
        }
        let is_end = matches!(line.as_slice(), b"\\.\n" | b"\\.\r\n" | b"\\.");
        Ok((!is_end).then_some(line))
    }

    /// Moves past one element of the text and returns its length.
    fn step(&self, inside: &mut Inside, line: &[u8], position: usize) -> usize {
        let here = &line[position..];
        let is_mysql = self.engine == Engine::MySql;
        match inside {
            Inside::LineComment => return here.len(),
            Inside::Quotes { end, has_backslash_escapes } => {
                if *has_backslash_escapes && here[0] == b'\\' && here.len() > 1 {
                    return 2;
                }
                if here[0] == *end {
                    *inside = Inside::Code;
                }
            }
            Inside::DollarQuotes { tag } => {
                if here.starts_with(tag) {
                    let length = tag.len();
                    *inside = Inside::Code;
                    return length;
                }
            }
            Inside::BlockComment { depth } => {
                if here.starts_with(b"*/") {
                    *depth -= 1;
                    if *depth == 0 {
                        *inside = Inside::Code;
                    }
                    return 2;
                }
                // Only MySQL ends all of them with the first `*/`.
                if here.starts_with(b"/*") && !is_mysql {
                    *depth += 1;
                    return 2;
                }
            }
            Inside::Code => {
                let is_dash_comment =
                    here.starts_with(b"--") && (!is_mysql || here.get(2).is_none_or(u8::is_ascii_whitespace));
                if is_dash_comment || (is_mysql && here[0] == b'#') {
                    *inside = Inside::LineComment;
                } else if here.starts_with(b"/*") {
                    *inside = Inside::BlockComment { depth: 1 };
                    return 2;
                } else if matches!(here[0], b'\'' | b'"' | b'`') {
                    let is_escape_text = here[0] == b'\'' && follows_escape_prefix(line, position);
                    let has_backslash_escapes = match self.engine {
                        Engine::Postgres => is_escape_text,
                        _ => here[0] != b'`',
                    };
                    *inside = Inside::Quotes { end: here[0], has_backslash_escapes };
                } else if self.engine == Engine::Postgres
                    && here[0] == b'$'
                    && !position.checked_sub(1).is_some_and(|before| is_name_byte(line[before]))
                    && let Some(tag) = dollar_tag(here)
                {
                    let length = tag.len();
                    *inside = Inside::DollarQuotes { tag };
                    return length;
                }
            }
        }
        1
    }

    fn read_delimiter_command(&mut self, line: &[u8]) -> bool {
        let words: Vec<&[u8]> = line.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()).collect();
        match words.as_slice() {
            [command, delimiter] if command.eq_ignore_ascii_case(b"delimiter") => {
                self.delimiter = delimiter.to_vec();
                true
            }
            _ => false,
        }
    }

    /// `\restrict` only guards psql itself, and pg_dump writes it into every dump. Others would change what runs.
    fn check_client_command(&self, line: &[u8]) -> Result<()> {
        let line_text = String::from_utf8_lossy(line);
        let command = line_text.split_whitespace().next().unwrap_or_default();
        if matches!(command, "\\restrict" | "\\unrestrict") {
            return Ok(());
        }
        bail!(said!(
            "Line %{line} is a command of the psql program (%{command}), not SQL",
            line = self.line,
            command
        ))
    }

    fn finish(
        &self,
        text: Vec<u8>,
        start_line: u64,
        has_code: bool,
        inside: &Inside,
    ) -> Result<Option<Statement>> {
        if !has_code {
            return Ok(None);
        }
        // Running half a statement could do something else than the whole one.
        if !matches!(inside, Inside::Code | Inside::LineComment) {
            bail!(said!("The statement at line %{start_line} never closes a quote or comment", start_line));
        }
        Ok(Some(Statement { line: start_line, text: decode(text, start_line)? }))
    }
}

fn decode(text: Vec<u8>, line: u64) -> Result<String> {
    match String::from_utf8(text) {
        Ok(text) => Ok(text.trim().to_owned()),
        Err(_) => bail!(said!("The statement at line %{line} is not UTF-8", line)),
    }
}

/// `E'...'`, where a backslash escapes, unlike in PostgreSQL's plain texts.
fn follows_escape_prefix(line: &[u8], quote: usize) -> bool {
    let Some(prefix) = quote.checked_sub(1) else { return false };
    let is_whole_word = !prefix.checked_sub(1).is_some_and(|before| is_name_byte(line[before]));
    line[prefix].eq_ignore_ascii_case(&b'e') && is_whole_word
}

fn dollar_tag(here: &[u8]) -> Option<Vec<u8>> {
    let end = here.iter().skip(1).position(|byte| *byte == b'$')? + 1;
    let name = &here[1..end];
    let is_tag = name.iter().all(|byte| is_name_byte(*byte)) && !name.first().is_some_and(u8::is_ascii_digit);
    is_tag.then(|| here[..=end].to_vec())
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(engine: Engine, script: &str) -> Vec<(u64, String)> {
        let mut reader = ScriptReader::new(script.as_bytes(), engine);
        let mut statements = Vec::new();
        while let Some(statement) = reader.next_statement().unwrap() {
            statements.push((statement.line, statement.text));
        }
        statements
    }

    #[test]
    fn a_semicolon_in_a_quote_comment_or_body_does_not_split() {
        let script = "-- a; b\nselect ';' ; select E'\\';' /* ; /* ; */ ; */;\n\
                      create function f() returns int as $x$ begin; return $$;$$; end; $x$ language sql;\n;\nselect 1";
        let statements = split(Engine::Postgres, script);
        let lines: Vec<u64> = statements.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, [2, 2, 3, 5]);
        assert!(statements[0].1.ends_with("select ';'"));
        assert_eq!(statements[1].1, "select E'\\';' /* ; /* ; */ ; */");
        assert!(statements[2].1.ends_with("$x$ language sql"));
        assert_eq!(statements[3].1, "select 1");
    }

    #[test]
    fn a_plain_backslash_does_not_escape_in_postgres_but_does_in_mysql() {
        assert_eq!(split(Engine::Postgres, r"select '\'; select 2").len(), 2);
        assert_eq!(split(Engine::MySql, r"select '\'; select 2'; select 3").len(), 2);
    }

    #[test]
    fn follows_the_delimiter_of_the_mysql_client() {
        let script = "DELIMITER $$\ncreate trigger t begin set @a = 1; end$$\nDELIMITER ;\n/*!40101 SET x=1 */;\nselect 1 # ;\n;";
        let statements = split(Engine::MySql, script);
        assert_eq!(statements.len(), 3);
        assert!(statements[0].1.ends_with("end"));
        assert_eq!(statements[1], (4, "/*!40101 SET x=1 */".into()));
    }

    #[test]
    fn reads_the_rows_of_a_dump() {
        let script = "COPY t (a) FROM stdin;\nit's; 1\n2\n\\.\n\nselect 1;";
        let mut reader = ScriptReader::new(script.as_bytes(), Engine::Postgres);
        assert_eq!(reader.next_statement().unwrap().unwrap().text, "COPY t (a) FROM stdin");
        assert_eq!(reader.next_copy_line().unwrap().unwrap(), b"it's; 1\n");
        assert_eq!(reader.next_copy_line().unwrap().unwrap(), b"2\n");
        assert_eq!(reader.next_copy_line().unwrap(), None);
        assert_eq!(reader.next_statement().unwrap().unwrap(), Statement { line: 6, text: "select 1".into() });
    }

    #[test]
    fn half_a_statement_is_an_error() {
        let mut reader = ScriptReader::new("delete from a where b = 'x".as_bytes(), Engine::Postgres);
        assert!(reader.next_statement().is_err());
        let mut reader = ScriptReader::new("\\! rm file\n".as_bytes(), Engine::Postgres);
        assert!(reader.next_statement().is_err());
    }
}
