//! Finds the parts of a text that are not code: quoted values, quoted names and comments. What looks like a
//! semicolon or a parameter in there is neither.

use std::ops::Range;

use crate::db::Engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Code,
    Quoted,
    Comment,
}

/// How an engine quotes and comments.
#[derive(Clone, Copy)]
struct Dialect {
    backslash_escapes: bool,
    dollar_quotes: bool,
    nested_comments: bool,
    /// `[name]`
    bracket_names: bool,
    hash_comments: bool,
    /// MySQL takes `--1` for two minus signs.
    dashes_need_space: bool,
}

fn dialect(engine: Engine) -> Dialect {
    Dialect {
        backslash_escapes: matches!(engine, Engine::MySql | Engine::ClickHouse),
        dollar_quotes: matches!(engine, Engine::Postgres | Engine::ClickHouse | Engine::Cassandra),
        nested_comments: matches!(engine, Engine::Postgres | Engine::SqlServer),
        bracket_names: matches!(engine, Engine::SqlServer | Engine::Sqlite),
        hash_comments: engine == Engine::MySql,
        dashes_need_space: engine == Engine::MySql,
    }
}

/// The part that starts at `start`. Code comes one character or one whole word at a time.
pub fn part_at(text: &str, start: usize, engine: Engine) -> (Part, Range<usize>) {
    let dialect = dialect(engine);
    let rest = &text[start..];
    let first = rest.chars().next().unwrap_or(' ');
    let (part, length) = match first {
        '\'' => {
            // E'..' in PostgreSQL. The E was a word of its own just before.
            let is_escape_string = engine == Engine::Postgres && ends_with_word_e(&text[..start]);
            (Part::Quoted, quoted_length(rest, '\'', dialect.backslash_escapes || is_escape_string))
        }
        '"' => (Part::Quoted, quoted_length(rest, '"', dialect.backslash_escapes)),
        '`' => (Part::Quoted, quoted_length(rest, '`', engine == Engine::ClickHouse)),
        '[' if dialect.bracket_names => (Part::Quoted, quoted_length(rest, ']', false)),
        '$' if dialect.dollar_quotes => match dollar_quoted_length(rest) {
            Some(length) => (Part::Quoted, length),
            None => (Part::Code, 1),
        },
        '-' if rest.starts_with("--") && (!dialect.dashes_need_space || is_followed_by_space(rest)) => {
            (Part::Comment, line_length(rest))
        }
        '#' if dialect.hash_comments => (Part::Comment, line_length(rest)),
        '/' if rest.starts_with("/*") => (Part::Comment, block_length(rest, dialect.nested_comments)),
        first if is_word_character(first) => {
            // A dollar sign inside a word belongs to it, so `a$b$` starts no quote.
            let end = rest.find(|character| !is_word_character(character) && character != '$');
            (Part::Code, end.unwrap_or(rest.len()))
        }
        first => (Part::Code, first.len_utf8()),
    };
    (part, start..start + length)
}

pub fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn ends_with_word_e(before: &str) -> bool {
    let mut backwards = before.chars().rev();
    matches!(backwards.next(), Some('e' | 'E')) && !backwards.next().is_some_and(is_word_character)
}

/// Up to and with the closing quote, or to the end when it is missing. A doubled quote does not close.
fn quoted_length(rest: &str, closing: char, backslash_escapes: bool) -> usize {
    let mut characters = rest.char_indices().skip(1).peekable();
    while let Some((position, character)) = characters.next() {
        if character == '\\' && backslash_escapes {
            characters.next();
        } else if character == closing {
            if characters.peek().is_some_and(|(_, next)| *next == closing) {
                characters.next();
            } else {
                return position + closing.len_utf8();
            }
        }
    }
    rest.len()
}

/// None when the dollar sign starts no quote, as in `$1`.
fn dollar_quoted_length(rest: &str) -> Option<usize> {
    let tag_end = 1 + rest[1..].find('$')?;
    let tag = &rest[1..tag_end];
    let is_tag = tag.chars().all(is_word_character) && !tag.starts_with(|first: char| first.is_ascii_digit());
    if !is_tag {
        return None;
    }
    let opening = &rest[..=tag_end];
    let after_opening = opening.len();
    let closing = rest[after_opening..].find(opening);
    Some(closing.map_or(rest.len(), |position| after_opening + position + opening.len()))
}

fn is_followed_by_space(rest: &str) -> bool {
    rest[2..].chars().next().is_none_or(|next| next.is_whitespace() || next.is_control())
}

/// Without the line break.
fn line_length(rest: &str) -> usize {
    rest.find('\n').unwrap_or(rest.len())
}

fn block_length(rest: &str, is_nested: bool) -> usize {
    let mut depth = 0;
    let mut position = 0;
    while position < rest.len() {
        let here = &rest[position..];
        if here.starts_with("/*") && (is_nested || depth == 0) {
            depth += 1;
            position += 2;
        } else if here.starts_with("*/") {
            depth -= 1;
            position += 2;
            if depth == 0 {
                return position;
            }
        } else {
            position += here.chars().next().map_or(1, char::len_utf8);
        }
    }
    rest.len()
}
