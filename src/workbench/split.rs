//! Cuts a text into the statements that run one by one.

use std::ops::Range;

use super::lexer::{Part, is_word_character, part_at};
use crate::db::Engine;

/// Where each statement is, without its delimiter and the space around it. What holds only comments is none.
pub fn split(text: &str, engine: Engine) -> Vec<Range<usize>> {
    match engine {
        Engine::Redis => lines(text),
        Engine::Qdrant | Engine::Elasticsearch => requests(text),
        Engine::MongoDb => documents(text),
        Engine::SqlServer => batches(text),
        _ if engine.looks_like_sql() => split_sql(text, engine),
        _ => trimmed(text, 0..text.len()).into_iter().collect(),
    }
}

/// The statement the cursor is in or behind. In the empty space before one, that one.
pub fn statement_at(text: &str, cursor: usize, engine: Engine) -> Option<Range<usize>> {
    let statements = split(text, engine);
    let is_behind_on_same_line = |statement: &Range<usize>| {
        statement.start <= cursor && (cursor <= statement.end || !text[statement.end..cursor].contains('\n'))
    };
    let current = statements.iter().rfind(|statement| is_behind_on_same_line(statement));
    let next = || statements.iter().find(|statement| statement.start > cursor);
    current.or_else(next).or(statements.last()).cloned()
}

pub struct Placed {
    /// Counted from 0, where its first word is.
    pub line: usize,
    pub range: Range<usize>,
}

/// Behind the comments that stand above a statement.
fn first_code(text: &str, start: usize, engine: Engine) -> usize {
    let mut position = start;
    while position < text.len() {
        let (part, range) = part_at(text, position, engine);
        if part != Part::Comment && !text[range.clone()].trim().is_empty() {
            return position;
        }
        position = range.end;
    }
    start
}

pub fn place_statements(text: &str, engine: Engine) -> Vec<Placed> {
    let (mut line, mut counted) = (0, 0);
    let place = |range: Range<usize>| {
        let start = first_code(text, range.start, engine);
        line += text[counted..start].matches('\n').count();
        counted = start;
        Placed { line, range }
    };
    split(text, engine).into_iter().map(place).collect()
}

fn split_sql(text: &str, engine: Engine) -> Vec<Range<usize>> {
    let mut statements = Vec::new();
    let mut delimiter = ";".to_owned();
    let mut start = 0;
    let mut position = 0;
    let mut has_code = false;
    let mut body = Body::default();
    while position < text.len() {
        if engine == Engine::MySql
            && !has_code
            && let Some((new_delimiter, end)) = delimiter_command(text, position)
        {
            delimiter = new_delimiter;
            start = end;
            position = end;
            continue;
        }
        let (part, range) = part_at(text, position, engine);
        let is_delimiter = part != Part::Comment
            && text[position..].starts_with(&delimiter)
            && (delimiter != ";" || !body.is_open());
        if is_delimiter {
            if has_code {
                statements.extend(trimmed(text, start..position));
            }
            position += delimiter.len();
            start = position;
            has_code = false;
            body = Body::default();
            continue;
        }
        let piece = &text[range.clone()];
        if piece == ";" {
            body.end_step();
        }
        if part == Part::Quoted || (part == Part::Code && !piece.trim().is_empty()) {
            has_code = true;
        }
        // An executable comment of MySQL is a statement.
        has_code |= engine == Engine::MySql && piece.starts_with("/*!");
        if part == Part::Code && piece.starts_with(is_word_character) {
            body.read(piece);
        }
        position = range.end;
    }
    if has_code {
        statements.extend(trimmed(text, start..text.len()));
    }
    statements
}

/// `DELIMITER //` on a line of its own, which the client understands and the server never sees.
fn delimiter_command(text: &str, position: usize) -> Option<(String, usize)> {
    let is_line_start =
        text[..position].chars().rev().find(|character| *character != ' ').is_none_or(|c| c == '\n');
    let line = text[position..].lines().next().unwrap_or_default();
    let (word, delimiter) = line.split_once(char::is_whitespace)?;
    let delimiter = delimiter.split_whitespace().next()?;
    (is_line_start && word.eq_ignore_ascii_case("delimiter"))
        .then(|| (delimiter.to_owned(), position + line.len()))
}

/// Follows `BEGIN … END` in the body of a routine or trigger, where a semicolon ends a step and not the statement.
#[derive(Default)]
struct Body {
    words_read: usize,
    is_create: bool,
    is_routine: bool,
    depth: usize,
    was_end: bool,
}

impl Body {
    /// The name of what is made comes at most this many words after CREATE, as in
    /// `CREATE OR REPLACE DEFINER = user @ host PROCEDURE`.
    const HEAD_WORDS: usize = 10;

    fn is_open(&self) -> bool {
        self.depth > 0
    }

    fn end_step(&mut self) {
        self.was_end = false;
    }

    fn read(&mut self, word: &str) {
        let is = |name: &str| word.eq_ignore_ascii_case(name);
        self.words_read += 1;
        if self.words_read == 1 {
            self.is_create = is("create");
        }
        let names_a_routine = ["function", "procedure", "trigger", "event"].into_iter().any(is);
        if self.is_create && self.words_read <= Self::HEAD_WORDS && names_a_routine {
            self.is_routine = true;
        }
        if !self.is_routine {
            return;
        }
        // `END IF` closes what a plain END does not, and IF never counted as an opening.
        let closes_a_step = self.was_end && ["if", "loop", "while", "repeat"].into_iter().any(is);
        let is_end_case = self.was_end && is("case");
        self.was_end = is("end");
        if closes_a_step {
            self.depth += 1;
        } else if is("begin") || (is("case") && self.is_open() && !is_end_case) {
            self.depth += 1;
        } else if is("end") {
            self.depth = self.depth.saturating_sub(1);
        }
    }
}

/// A command of Redis is a line.
fn lines(text: &str) -> Vec<Range<usize>> {
    let mut start = 0;
    let mut commands = Vec::new();
    for line in text.split_inclusive('\n') {
        let range = start..start + line.len();
        start = range.end;
        if !line.trim_start().starts_with('#') {
            commands.extend(trimmed(text, range));
        }
    }
    commands
}

/// A request starts on a line with a method, and its body goes on until the next one.
fn requests(text: &str) -> Vec<Range<usize>> {
    let mut starts = Vec::new();
    let mut position = 0;
    for line in text.split_inclusive('\n') {
        let word = line.split_whitespace().next().unwrap_or_default();
        if ["GET", "POST", "PUT", "PATCH", "DELETE"].iter().any(|method| word.eq_ignore_ascii_case(method)) {
            starts.push(position);
        }
        position += line.len();
    }
    // What stands before the first method is sent too, so the driver can say what is wrong with it.
    if starts.first().is_none_or(|first| *first > 0) {
        starts.insert(0, 0);
    }
    let ends = starts.iter().skip(1).copied().chain([text.len()]);
    starts.iter().copied().zip(ends).filter_map(|(start, end)| trimmed(text, start..end)).collect()
}

/// One JSON document after another. The rest after a mistake stays together, so the server can say what is wrong.
fn documents(text: &str) -> Vec<Range<usize>> {
    let mut documents = serde_json::Deserializer::from_str(text).into_iter::<serde::de::IgnoredAny>();
    let mut found = Vec::new();
    let mut start = 0;
    while let Some(Ok(_)) = documents.next() {
        found.extend(trimmed(text, start..documents.byte_offset()));
        start = documents.byte_offset();
    }
    found.extend(trimmed(text, start..text.len()));
    found
}

/// SQL Server runs a batch at once, and a variable lives as long as its batch. `GO` on a line of its own ends one.
fn batches(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut position = 0;
    let mut has_code = false;
    while position < text.len() {
        let (part, range) = part_at(text, position, Engine::SqlServer);
        let line_start = text[..position].rfind('\n').map_or(0, |line_break| line_break + 1);
        let line_end = text[position..].find('\n').map_or(text.len(), |length| position + length + 1);
        if part == Part::Code && text[line_start..line_end].trim().eq_ignore_ascii_case("go") {
            found.extend(trimmed(text, start..line_start).filter(|_| has_code));
            (start, position, has_code) = (line_end, line_end, false);
            continue;
        }
        has_code |= part != Part::Comment && !text[range.clone()].trim().is_empty();
        position = range.end;
    }
    found.extend(trimmed(text, start..text.len()).filter(|_| has_code));
    found
}

/// None when there is nothing but space.
fn trimmed(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let piece = &text[range.clone()];
    let start = range.start + piece.len() - piece.trim_start().len();
    let end = start + piece.trim().len();
    (start < end).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statements(text: &str, engine: Engine) -> Vec<&str> {
        split(text, engine).into_iter().map(|range| &text[range]).collect()
    }

    #[test]
    fn a_semicolon_in_a_value_a_name_or_a_comment_ends_nothing() {
        let text =
            "select 'a;''b' -- c;\n, \"d;e\" /* f; /* g; */ h; */;\nselect $x$ ; $y$ ; $x$, $$;$$ ;; -- end;";
        assert_eq!(
            statements(text, Engine::Postgres),
            ["select 'a;''b' -- c;\n, \"d;e\" /* f; /* g; */ h; */", "select $x$ ; $y$ ; $x$, $$;$$",]
        );
    }

    #[test]
    fn a_backslash_escapes_only_where_the_engine_says_so() {
        let text = r"select 'a\'; select 'b'";
        assert_eq!(statements(text, Engine::Postgres), [r"select 'a\'", "select 'b'"]);
        assert_eq!(statements(text, Engine::MySql), [text]);
        assert_eq!(statements(r"select E'a\'; b'; select 2", Engine::Postgres).len(), 2);
        assert_eq!(statements(r"select name'a\'; select 2", Engine::Postgres).len(), 2);
    }

    #[test]
    fn mysql_follows_delimiter_and_its_own_comments() {
        let text = "delimiter //\ncreate trigger t begin set @a = 1; set @b = 2; end//\ndelimiter ;\nselect 5--1; # no; \nselect 2 -- x;\n; /*!40101 SET NAMES utf8 */;";
        assert_eq!(
            statements(text, Engine::MySql),
            [
                "create trigger t begin set @a = 1; set @b = 2; end",
                "select 5--1",
                "# no; \nselect 2 -- x;",
                "/*!40101 SET NAMES utf8 */",
            ]
        );
    }

    #[test]
    fn a_routine_stays_whole_without_a_delimiter() {
        let routine = "CREATE DEFINER = `a`@`%` PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; SELECT CASE WHEN 1 THEN 2 END; CASE 1 WHEN 1 THEN SELECT 1; END CASE; END";
        let text = format!("{routine}; SELECT 1");
        assert_eq!(statements(&text, Engine::MySql), [routine, "SELECT 1"]);
        let atomic = "create function f() returns int begin atomic select 1; select 2; end; select 3";
        assert_eq!(statements(atomic, Engine::Postgres).len(), 2);
        assert_eq!(statements("BEGIN; UPDATE t SET a = 1; END; select 1", Engine::Postgres).len(), 4);
    }

    #[test]
    fn other_languages_have_their_own_statements() {
        assert_eq!(statements("GET a\n\n# note\nHGETALL b;c\n", Engine::Redis), ["GET a", "HGETALL b;c"]);
        assert_eq!(
            statements("GET /collections\nPOST /x\n{\n \"limit\": 1\n}\n", Engine::Qdrant),
            ["GET /collections", "POST /x\n{\n \"limit\": 1\n}"]
        );
        assert_eq!(
            statements("{\"a\": 1}\n{\"b\": 2} {oops", Engine::MongoDb),
            ["{\"a\": 1}", "{\"b\": 2}", "{oops"]
        );
        assert_eq!(
            statements(
                "declare @a int; set @a = 1\nGO\nselect 'x\ngo\n', [a;go]\n go \n-- done",
                Engine::SqlServer
            ),
            ["declare @a int; set @a = 1", "select 'x\ngo\n', [a;go]"]
        );
        assert_eq!(statements("select [a;b]; select 2", Engine::Sqlite).len(), 2);
    }

    #[test]
    fn the_cursor_picks_the_statement_it_touches() {
        let text = "select 1; select 2;\n\nselect 3;  \n";
        let at = |cursor| statement_at(text, cursor, Engine::Postgres).map(|range| &text[range]);
        assert_eq!([at(0), at(8), at(9)], [Some("select 1"); 3]);
        assert_eq!([at(10), at(19)], [Some("select 2"); 2]);
        assert_eq!([at(20), at(21), at(31), at(text.len())], [Some("select 3"); 4]);
        assert_eq!(statement_at(" -- only a note", 3, Engine::Postgres), None);
    }

    #[test]
    fn each_statement_knows_its_line() {
        let text = "-- first\nselect 1;\n\nselect 'é\n;';  select 3";
        let placed = place_statements(text, Engine::Postgres);
        let lines: Vec<usize> = placed.iter().map(|placed| placed.line).collect();
        assert_eq!(lines, [1, 3, 4]);
        assert_eq!(&text[placed[2].range.clone()], "select 3");
    }
}
