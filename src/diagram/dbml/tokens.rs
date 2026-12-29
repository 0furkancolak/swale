//! Cuts DBML into words, texts and signs.

use std::ops::Range;

use super::Problem;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Word(String),
    Number(String),
    /// A name in double quotes.
    Quoted(String),
    /// In single or triple quotes.
    Text(String),
    /// In backticks.
    Expression(String),
    /// With its #.
    Color(String),
    Sign(char),
    NewLine,
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub line: usize,
    pub range: Range<usize>,
}

struct Cutter<'a> {
    source: &'a str,
    at: usize,
    line: usize,
}

pub fn cut(source: &str) -> Result<Vec<Token>, Problem> {
    let mut cutter = Cutter { source, at: 0, line: 1 };
    cutter.skip_front_matter();
    let mut tokens = Vec::new();
    loop {
        cutter.skip_blanks_and_comments()?;
        let (start, line) = (cutter.at, cutter.line);
        let kind = cutter.next_kind()?;
        let is_end = kind == Kind::End;
        tokens.push(Token { kind, line, range: start..cutter.at });
        if is_end {
            return Ok(tokens);
        }
    }
}

impl<'a> Cutter<'a> {
    fn rest(&self) -> &'a str {
        &self.source[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn take(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.at += next.len_utf8();
        if next == '\n' {
            self.line += 1;
        }
        Some(next)
    }

    fn take_while(&mut self, belongs: impl Fn(char) -> bool) -> &'a str {
        let start = self.at;
        while self.peek().is_some_and(&belongs) {
            self.take();
        }
        &self.source[start..self.at]
    }

    /// Settings of the file between two lines of `---`, which only dbdiagram.io uses.
    fn skip_front_matter(&mut self) {
        let Some(body) = self.source.strip_prefix("---\n") else { return };
        let Some(length) = body.find("\n---") else { return };
        let end = "---\n".len() + length + "\n---".len();
        while self.at < end {
            self.take();
        }
    }

    fn skip_blanks_and_comments(&mut self) -> Result<(), Problem> {
        loop {
            self.take_while(|next| next != '\n' && (next.is_whitespace() || next == '\u{feff}'));
            if self.rest().starts_with("//") {
                self.take_while(|next| next != '\n');
            } else if self.rest().starts_with("/*") {
                self.at += 2;
                self.take_until("*/", &tr!("This comment is not closed with */"))?;
            } else {
                return Ok(());
            }
        }
    }

    /// Everything before `end`, which is consumed too.
    fn take_until(&mut self, end: &str, if_missing: &str) -> Result<&'a str, Problem> {
        let (start, line) = (self.at, self.line);
        while !self.rest().starts_with(end) {
            if self.take().is_none() {
                return Err(Problem { line, message: if_missing.to_owned() });
            }
        }
        self.at += end.len();
        Ok(&self.source[start..self.at - end.len()])
    }

    fn next_kind(&mut self) -> Result<Kind, Problem> {
        if self.rest().starts_with("'''") {
            self.at += 3;
            return Ok(Kind::Text(self.long_text()?));
        }
        let Some(next) = self.peek() else { return Ok(Kind::End) };
        if is_word_part(next) {
            let word = self.take_while(is_word_part);
            if !word.chars().all(|part| part.is_ascii_digit()) {
                return Ok(Kind::Word(word.to_owned()));
            }
            return Ok(Kind::Number(self.number(word)));
        }
        self.take();
        Ok(match next {
            '\n' => Kind::NewLine,
            '\'' => Kind::Text(self.short_text('\'', &tr!("This text is not closed with '"))?),
            '"' => Kind::Quoted(self.short_text('"', &tr!("This name is not closed with \""))?),
            '`' => Kind::Expression(self.expression()?),
            '#' => Kind::Color(format!("#{}", self.take_while(|next| next.is_ascii_hexdigit()))),
            sign => Kind::Sign(sign),
        })
    }

    /// Up to the closing backtick. Two of them stand for one, because MySQL writes names between backticks.
    fn expression(&mut self) -> Result<String, Problem> {
        let mut text = String::new();
        loop {
            text.push_str(self.take_until("`", &tr!("This expression is not closed with `"))?);
            if self.peek() != Some('`') {
                return Ok(text.trim().to_owned());
            }
            self.take();
            text.push('`');
        }
    }

    fn number(&mut self, whole: &str) -> String {
        let has_fraction =
            self.rest().starts_with('.') && self.rest()[1..].starts_with(|next: char| next.is_ascii_digit());
        if !has_fraction {
            return whole.to_owned();
        }
        self.take();
        format!("{whole}.{}", self.take_while(|next| next.is_ascii_alphanumeric()))
    }

    fn short_text(&mut self, quote: char, if_missing: &str) -> Result<String, Problem> {
        let line = self.line;
        let mut text = String::new();
        loop {
            match self.take() {
                None | Some('\n') => return Err(Problem { line, message: if_missing.to_owned() }),
                Some('\\') => match self.take() {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some(escaped @ ('\'' | '"' | '`' | '\\')) => text.push(escaped),
                    // Not an escape, such as the \d of a pattern.
                    Some(other) => text.extend(['\\', other]),
                    None => {}
                },
                Some(next) if next == quote => return Ok(text),
                Some(next) => text.push(next),
            }
        }
    }

    /// Up to the closing `'''`, without the indentation that all lines share.
    fn long_text(&mut self) -> Result<String, Problem> {
        let line = self.line;
        let mut text = String::new();
        while !self.rest().starts_with("'''") {
            match self.take() {
                None => {
                    return Err(Problem { line, message: tr!("This text is not closed with '''") });
                }
                Some('\\') => match self.take() {
                    // The line goes on.
                    Some('\n') => {}
                    Some(escaped @ ('\'' | '\\')) => text.push(escaped),
                    Some(other) => text.extend(['\\', other]),
                    None => {}
                },
                Some(next) => text.push(next),
            }
        }
        self.at += 3;
        Ok(without_shared_indent(&text))
    }
}

fn is_word_part(next: char) -> bool {
    next.is_alphanumeric() || next == '_' || next == '$'
}

fn without_shared_indent(text: &str) -> String {
    let indent_of = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let lines: Vec<_> = text.split('\n').collect();
    let written = lines.iter().filter(|line| !line.trim().is_empty());
    // Text right after the opening quotes says nothing about the others.
    let shared = written
        .filter(|line| lines.len() == 1 || !std::ptr::eq(**line, lines[0]))
        .map(|line| indent_of(line))
        .min()
        .unwrap_or(0);
    let lines: Vec<_> = lines.iter().map(|line| &line[shared.min(indent_of(line))..]).collect();
    lines.join("\n").trim_matches('\n').trim_end().to_owned()
}
