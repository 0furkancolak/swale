//! What can be typed next in the filter of a table: its columns, the operators that fit one, its known values,
//! and what joins two conditions. It reads conditions one after the other, and stays silent about anything else.

use std::ops::Range;

use crate::{
    db::{Engine, sql::name_for},
    suggest::{Suggestion, Suggestions},
    workbench::lexer::{Part, is_word_character, part_at},
};

const MAX_SUGGESTIONS: usize = 50;

#[derive(Clone, Debug, Default)]
pub struct KnownColumn {
    pub name: String,
    pub data_type: String,
    pub is_numeric: bool,
    pub accepts_null: bool,
    /// All that an enum allows, without quotes. Empty for every other type.
    pub values: Vec<String>,
}

impl KnownColumn {
    /// Text that people write in upper and lower case. SQLite has columns without a type.
    pub(super) fn holds_text(&self) -> bool {
        let data_type = self.data_type.to_lowercase();
        let is_text = ["char", "text", "string", "clob"].iter().any(|name| data_type.contains(name));
        self.values.is_empty() && !self.is_numeric && (is_text || data_type.is_empty())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Word,
    Symbol,
    /// A quoted value.
    Text,
    /// A quoted name.
    Name,
}

pub(super) struct Token<'a> {
    pub(super) kind: Kind,
    pub(super) text: &'a str,
    pub(super) start: usize,
}

impl Token<'_> {
    pub(super) fn is(&self, word: &str) -> bool {
        self.text.eq_ignore_ascii_case(word)
    }

    /// Without the quotes around it.
    pub(super) fn name(&self) -> &str {
        match self.kind {
            Kind::Name => self.text.trim_matches(['"', '`', '[', ']']),
            _ => self.text,
        }
    }
}

/// What the text before the cursor asks for.
#[derive(Clone, Copy)]
enum Expected<'a> {
    Column,
    /// `start` is where the operator begins, which can be several words.
    Operator {
        column: &'a KnownColumn,
        start: Option<usize>,
    },
    Value(&'a KnownColumn),
    /// Between the parentheses of IN.
    ValueInList(&'a KnownColumn),
    /// The first value of BETWEEN, or the AND behind it.
    LowerValue(&'a KnownColumn),
    BetweenAnd(&'a KnownColumn),
    Join,
    /// Something this does not read, up to the next AND or OR.
    Unknown,
}

pub fn suggest_filter(before: &str, engine: Engine, columns: &[KnownColumn]) -> Suggestions {
    let found = match engine {
        Engine::Redis => None,
        Engine::MongoDb | Engine::Qdrant => suggest_json(before, engine, columns),
        _ => suggest_condition(before, engine, columns),
    };
    found.unwrap_or_default()
}

fn suggest_condition(before: &str, engine: Engine, columns: &[KnownColumn]) -> Option<Suggestions> {
    let mut tokens = tokens(before, engine)?;
    let typed = tokens.pop_if(|token| is_unfinished(token, before));
    let expected = tokens.iter().fold(Expected::Column, |expected, token| after(expected, token, columns));
    let has_room =
        typed.is_some() || before.ends_with(|last: char| last.is_whitespace() || "(,".contains(last));
    if !has_room {
        return None;
    }
    let word_start = typed.as_ref().map_or(before.len(), |token| token.start);
    let typed_text = &before[word_start..];
    Some(match expected {
        // A list in a field where nothing was typed yet would only be in the way.
        Expected::Column if before.trim().is_empty() => return None,
        Expected::Column => {
            let names = columns.iter().map(|column| Suggestion {
                label: column.name.clone(),
                inserted: inserted_name(&column.name, engine),
                detail: column.data_type.clone(),
            });
            matching(names.collect(), typed_text, word_start)
        }
        Expected::Operator { column, start } => {
            let start = start.unwrap_or(word_start);
            let operators = operators_for(column, engine).into_iter().map(|operator| Suggestion {
                label: operator.to_owned(),
                inserted: operator.trim_end_matches("…)").to_owned(),
                detail: String::new(),
            });
            matching(operators.collect(), &before[start..], start)
        }
        Expected::Value(column) | Expected::ValueInList(column) | Expected::LowerValue(column) => {
            matching(values_of(column), typed_text, word_start)
        }
        Expected::BetweenAnd(_) => matching(words(&["AND"]), typed_text, word_start),
        Expected::Join => matching(words(&["AND", "OR"]), typed_text, word_start),
        Expected::Unknown => return None,
    })
}

/// The token at the cursor is still being typed, unless it is a value whose quotes are closed.
fn is_unfinished(token: &Token, before: &str) -> bool {
    let touches_cursor = token.start + token.text.len() == before.len();
    let is_closed = token.text.len() > 1 && token.text.ends_with(['\'', '"', '`', ']']);
    match token.kind {
        Kind::Word => touches_cursor,
        Kind::Symbol => touches_cursor && token.text.contains(['=', '<', '>', '!']),
        Kind::Text | Kind::Name => touches_cursor && !is_closed,
    }
}

fn after<'a>(expected: Expected<'a>, token: &Token, columns: &'a [KnownColumn]) -> Expected<'a> {
    let is_value = matches!(token.kind, Kind::Word | Kind::Text);
    match expected {
        Expected::Column if token.is("(") || token.is("NOT") => Expected::Column,
        Expected::Column => {
            let is_it = |column: &&KnownColumn| column.name.eq_ignore_ascii_case(token.name());
            match columns.iter().find(is_it) {
                Some(column) => Expected::Operator { column, start: None },
                None => Expected::Unknown,
            }
        }
        Expected::Operator { column, start } => match token.text.to_ascii_uppercase().as_str() {
            "NOT" | "IS" => Expected::Operator { column, start: Some(start.unwrap_or(token.start)) },
            "IN" => Expected::ValueInList(column),
            "BETWEEN" => Expected::LowerValue(column),
            "NULL" => Expected::Join,
            "LIKE" | "ILIKE" => Expected::Value(column),
            symbols if symbols.contains(['=', '<', '>']) => Expected::Value(column),
            _ => Expected::Unknown,
        },
        Expected::Value(column) if token.is("-") => Expected::Value(column),
        Expected::Value(_) if is_value => Expected::Join,
        Expected::ValueInList(_) if token.is(")") => Expected::Join,
        Expected::ValueInList(column) => Expected::ValueInList(column),
        Expected::LowerValue(column) if token.is("-") => Expected::LowerValue(column),
        Expected::LowerValue(column) if is_value => Expected::BetweenAnd(column),
        Expected::BetweenAnd(column) if token.is("AND") => Expected::Value(column),
        // The rest of a number such as 7.5, whose point is a token of its own.
        Expected::BetweenAnd(column) => Expected::BetweenAnd(column),
        Expected::Join if token.is(")") || token.is(".") => Expected::Join,
        Expected::Join | Expected::Unknown if token.is("AND") || token.is("OR") => Expected::Column,
        Expected::Join
            if token.kind == Kind::Word && token.text.starts_with(|c: char| c.is_ascii_digit()) =>
        {
            Expected::Join
        }
        _ => Expected::Unknown,
    }
}

/// A condition such as `status = 'paid'` or `status LIKE 'p%'`.
pub(super) struct TextTest {
    pub(super) column: String,
    /// Without its quotes.
    pub(super) value: String,
    pub(super) range: Range<usize>,
    pub(super) value_range: Range<usize>,
    pub(super) is_pattern: bool,
}

/// The ones that ask for a text, not those that exclude it. Empty for a filter this does not fully read.
pub(super) fn text_tests(text: &str, engine: Engine, columns: &[KnownColumn]) -> Vec<TextTest> {
    // What a comment at the end says does not matter here.
    let code_end = comment_start(text, engine);
    let tokens = tokens(&text[..code_end], engine).unwrap_or_default();
    if tokens.windows(2).any(|pair| pair[0].is("NOT") && pair[1].is("(")) {
        return Vec::new();
    }
    let mut expected = Expected::Column;
    let mut tests = Vec::new();
    for (position, token) in tokens.iter().enumerate() {
        if let (Expected::Value(column), Kind::Text) = (expected, token.kind)
            && column.holds_text()
            && position >= 2
        {
            let (name, operator) = (&tokens[position - 2], &tokens[position - 1]);
            let is_excluding = name.is("NOT") || (position >= 3 && tokens[position - 3].is("NOT"));
            let is_test = operator.is("=") || operator.is("LIKE");
            let ends_there = tokens
                .get(position + 1)
                .is_none_or(|next| ["AND", "OR", ")"].iter().any(|ending| next.is(ending)));
            // How a backslash reads depends on the engine and its settings.
            if is_test && !is_excluding && ends_there && token.text.len() > 1 && !token.text.contains('\\') {
                let end = token.start + token.text.len();
                tests.push(TextTest {
                    column: column.name.clone(),
                    value: token.text[1..token.text.len() - 1].replace("''", "'"),
                    range: name.start..end,
                    value_range: token.start..end,
                    is_pattern: operator.is("LIKE"),
                });
            }
        }
        expected = after(expected, token, columns);
    }
    tests
}

fn comment_start(text: &str, engine: Engine) -> usize {
    let mut position = 0;
    while position < text.len() {
        let (part, range) = part_at(text, position, engine);
        if part == Part::Comment {
            break;
        }
        position = range.end;
    }
    position
}

/// None when there is a comment, which nobody needs help with.
pub(super) fn tokens(text: &str, engine: Engine) -> Option<Vec<Token<'_>>> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut position = 0;
    while position < text.len() {
        let (part, range) = part_at(text, position, engine);
        let mut end = range.end;
        let piece = &text[range];
        let is_comparison = |character: char| "=<>!".contains(character);
        let kind = match part {
            Part::Comment => return None,
            Part::Quoted if piece.starts_with('\'') => Kind::Text,
            // MySQL takes both for a value.
            Part::Quoted if piece.starts_with('"') && engine == Engine::MySql => Kind::Text,
            Part::Quoted => Kind::Name,
            Part::Code if piece.starts_with(is_word_character) => Kind::Word,
            Part::Code => Kind::Symbol,
        };
        if kind == Kind::Symbol && piece.starts_with(is_comparison) {
            let rest = &text[position..];
            end = position + rest.find(|character| !is_comparison(character)).unwrap_or(rest.len());
        }
        if !piece.trim().is_empty() {
            tokens.push(Token { kind, text: &text[position..end], start: position });
        }
        position = end;
    }
    Some(tokens)
}

/// Only a name that needs its quotes gets them.
fn inserted_name(name: &str, engine: Engine) -> String {
    let is_plain = !name.starts_with(|first: char| first.is_ascii_digit())
        && name.chars().all(|character| is_word_character(character) && !character.is_ascii_uppercase());
    if is_plain { name.to_owned() } else { name_for(engine, name) }
}

fn operators_for(column: &KnownColumn, engine: Engine) -> Vec<&'static str> {
    let data_type = column.data_type.to_lowercase();
    let is_one_of = |names: &[&str]| names.iter().any(|name| data_type.contains(name));
    let mut operators = if is_boolean(&data_type) {
        vec!["=", "<>"]
    } else if !column.values.is_empty() || is_one_of(&["uuid", "uniqueidentifier"]) {
        vec!["=", "<>", "IN (…)", "NOT IN (…)"]
    } else if is_one_of(&["json", "blob", "bytea", "binary", "vector", "[]", "array", "map("]) {
        Vec::new()
    } else if column.is_numeric || is_one_of(&["date", "time", "year", "interval"]) {
        vec!["=", "<>", "<", "<=", ">", ">=", "BETWEEN", "IN (…)", "NOT IN (…)"]
    } else {
        let mut operators = vec!["=", "<>", "LIKE", "NOT LIKE"];
        if matches!(engine, Engine::Postgres | Engine::ClickHouse) {
            operators.extend(["ILIKE", "NOT ILIKE"]);
        }
        operators.extend(["IN (…)", "NOT IN (…)", "<", "<=", ">", ">=", "BETWEEN"]);
        operators
    };
    if column.accepts_null {
        operators.extend(["IS NULL", "IS NOT NULL"]);
    }
    operators
}

fn is_boolean(data_type: &str) -> bool {
    data_type.contains("bool") || data_type == "tinyint(1)"
}

fn values_of(column: &KnownColumn) -> Vec<Suggestion> {
    if is_boolean(&column.data_type.to_lowercase()) {
        return words(&["true", "false"]);
    }
    let literals = column.values.iter().map(|value| Suggestion {
        label: value.clone(),
        inserted: format!("'{}'", value.replace('\'', "''")),
        detail: String::new(),
    });
    literals.collect()
}

fn words(words: &[&str]) -> Vec<Suggestion> {
    let suggestion = |word: &&str| Suggestion {
        label: word.to_string(),
        inserted: word.to_string(),
        detail: String::new(),
    };
    words.iter().map(suggestion).collect()
}

/// Names that begin with what was typed come before those that only hold it. Nothing when it is all there
/// already, so that Enter runs the filter.
fn matching(list: Vec<Suggestion>, typed: &str, word_start: usize) -> Suggestions {
    let typed = typed.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let typed = typed.trim_start_matches(['\'', '"', '`', '[']);
    if !typed.is_empty() && list.iter().any(|suggestion| suggestion.label.to_lowercase() == typed) {
        return Suggestions::default();
    }
    let begins = |suggestion: &Suggestion| suggestion.label.to_lowercase().starts_with(typed);
    let (mut found, others): (Vec<_>, Vec<_>) = list.into_iter().partition(begins);
    found.extend(others.into_iter().filter(|suggestion| suggestion.label.to_lowercase().contains(typed)));
    found.truncate(MAX_SUGGESTIONS);
    Suggestions { word_start, list: found }
}

// The filters that are JSON

const MONGODB_JOINS: &[&str] = &["$and", "$or", "$nor"];
const MONGODB_TESTS: &[&str] =
    &["$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$exists", "$regex", "$not"];
const QDRANT_JOINS: &[&str] = &["must", "should", "must_not"];
const QDRANT_CONDITIONS: &[&str] = &["key", "match", "range", "is_empty", "is_null", "has_id"];

/// Where a JSON text ends: inside a quote, and the names of the objects around it from the outside in.
struct OpenQuote {
    start: usize,
    is_key: bool,
    /// The key each open object stands under, empty for the outermost and for those in a list.
    around: Vec<String>,
    /// The key whose value is being typed.
    key: String,
}

fn suggest_json(before: &str, engine: Engine, columns: &[KnownColumn]) -> Option<Suggestions> {
    let quote = open_quote(before)?;
    let parent = quote.around.last().map_or("", String::as_str);
    let is_list = |key: &str| key.is_empty() || key.starts_with("$");
    let fields = || columns.iter().map(|column| (column.name.as_str(), column.data_type.as_str()));
    let plain = |names: &'static [&'static str]| names.iter().map(|name| (*name, ""));
    let names: Vec<(&str, &str)> = match (engine, quote.is_key) {
        (Engine::MongoDb, true) if is_list(parent) => fields().chain(plain(MONGODB_JOINS)).collect(),
        (Engine::MongoDb, true) => plain(MONGODB_TESTS).collect(),
        (Engine::Qdrant, true) => match parent {
            "" if quote.around.len() == 1 => plain(QDRANT_JOINS).collect(),
            "" => plain(QDRANT_CONDITIONS).chain(plain(QDRANT_JOINS)).collect(),
            "match" => plain(&["value", "any", "except", "text"]).collect(),
            "range" => plain(&["gt", "gte", "lt", "lte"]).collect(),
            _ => return None,
        },
        (Engine::Qdrant, false) if quote.key == "key" => fields().collect(),
        _ => return None,
    };
    let ending = if quote.is_key { ": " } else { "" };
    let suggestions = names.into_iter().map(|(name, detail)| Suggestion {
        label: name.to_owned(),
        inserted: format!("{}{ending}", serde_json::Value::from(name)),
        detail: detail.to_owned(),
    });
    Some(matching(suggestions.collect(), &before[quote.start..], quote.start))
}

fn open_quote(text: &str) -> Option<OpenQuote> {
    /// `{` or `[`, and the key it stands under.
    struct Open {
        is_object: bool,
        under: String,
        key: String,
        is_value_next: bool,
    }
    let mut open: Vec<Open> = Vec::new();
    let mut characters = text.char_indices();
    while let Some((start, character)) = characters.next() {
        match character {
            '{' | '[' => {
                let under = open.last().filter(|outer| outer.is_object).map(|outer| outer.key.clone());
                let is_object = character == '{';
                let under = under.unwrap_or_default();
                open.push(Open { is_object, under, key: String::new(), is_value_next: false });
            }
            '}' | ']' => _ = open.pop()?,
            ':' => open.last_mut()?.is_value_next = true,
            ',' => open.last_mut()?.is_value_next = false,
            '"' => {
                let mut content = String::new();
                let is_closed = loop {
                    match characters.next() {
                        Some((_, '"')) => break true,
                        Some((_, '\\')) => content.extend(characters.next().map(|(_, escaped)| escaped)),
                        Some((_, character)) => content.push(character),
                        None => break false,
                    }
                };
                let inside = open.last_mut()?;
                let is_key = inside.is_object && !inside.is_value_next;
                if is_closed {
                    if is_key {
                        inside.key = content;
                    }
                    continue;
                }
                let key = inside.key.clone();
                let around = open.into_iter().filter(|open| open.is_object).map(|open| open.under);
                return Some(OpenQuote { start, is_key, around: around.collect(), key });
            }
            _ => {}
        }
    }
    None
}

/// The values in a type such as `enum('new','paid')` of MySQL or `Enum8('new' = 1)` of ClickHouse.
pub fn values_in_type(data_type: &str, engine: Engine) -> Vec<String> {
    let Some(start) = data_type.to_ascii_lowercase().find("enum") else { return Vec::new() };
    let Some(tokens) = tokens(&data_type[start..], engine) else { return Vec::new() };
    let texts = tokens.iter().filter(|token| token.kind == Kind::Text && token.text.len() > 1);
    texts.map(|token| token.text[1..token.text.len() - 1].replace("''", "'")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> Vec<KnownColumn> {
        let column = |name: &str, data_type: &str| KnownColumn {
            name: name.into(),
            data_type: data_type.into(),
            is_numeric: data_type == "integer",
            accepts_null: data_type == "text",
            values: Vec::new(),
        };
        let mut status = column("status", "order_status");
        status.values = vec!["new".into(), "paid".into()];
        vec![
            column("id", "integer"),
            column("invoice_id", "integer"),
            column("min_price", "integer"),
            column("note", "text"),
            column("is_paid", "boolean"),
            column("Order", "text"),
            status,
        ]
    }

    fn labels(before: &str, engine: Engine) -> Vec<String> {
        suggest_filter(before, engine, &columns()).list.into_iter().map(|found| found.label).collect()
    }

    fn sql(before: &str) -> Vec<String> {
        labels(before, Engine::Postgres)
    }

    #[test]
    fn a_condition_is_completed_step_by_step() {
        assert_eq!(sql("in"), ["invoice_id", "min_price"]);
        assert_eq!(sql("id "), ["=", "<>", "<", "<=", ">", ">=", "BETWEEN", "IN (…)", "NOT IN (…)"]);
        assert_eq!(sql("status "), ["=", "<>", "IN (…)", "NOT IN (…)"]);
        assert_eq!(sql("note is n"), ["IS NULL", "IS NOT NULL"]);
        assert_eq!(sql("status = "), ["new", "paid"]);
        assert_eq!(sql("status in ('new', 'p"), ["paid"]);
        assert_eq!(sql("is_paid = t"), ["true"]);
        assert_eq!(sql("id = 7 "), ["AND", "OR"]);
        assert_eq!(sql("id = 7 a"), ["AND"]);
        assert_eq!(sql("id between 1.5 "), ["AND"]);
        assert_eq!(sql("id between 1 and 2 "), ["AND", "OR"]);
        assert_eq!(sql("(id = 7 or note like 'x%') and st"), ["status"]);
        assert_eq!(sql("lower(note) = 'x' and st"), ["status"]);
    }

    #[test]
    fn nothing_opens_where_enter_should_run_the_filter() {
        for done in ["", " ", "id = 7", "id = 7.5", "status = 'paid'", "note is null", "id", "note = 'a b"] {
            assert_eq!(sql(done), Vec::<String>::new(), "{done}");
        }
        assert_eq!(sql("lower("), Vec::<String>::new());
        assert_eq!(sql("id = 7 -- a"), Vec::<String>::new());
        assert_eq!(labels("user:", Engine::Redis), Vec::<String>::new());
    }

    #[test]
    fn a_choice_replaces_what_was_typed() {
        let found = suggest_filter("id = 1 and ord", Engine::Postgres, &columns());
        assert_eq!((found.word_start, found.list[0].inserted.as_str()), (11, "\"Order\""));
        let found = suggest_filter("status = 'pa", Engine::Postgres, &columns());
        assert_eq!((found.word_start, found.list[0].inserted.as_str()), (9, "'paid'"));
        let found = suggest_filter("note is not", Engine::Postgres, &columns());
        assert_eq!((found.word_start, found.list[0].inserted.as_str()), (5, "IS NOT NULL"));
    }

    #[test]
    fn json_filters_know_where_a_field_goes() {
        let mongodb = |before| labels(before, Engine::MongoDb);
        assert_eq!(mongodb(r#"{"stat"#), ["status"]);
        assert_eq!(mongodb(r#"{"$or": [{"no"#), ["note", "$nor"]);
        assert_eq!(mongodb(r#"{"id": {"$g"#), ["$gt", "$gte"]);
        assert_eq!(mongodb(r#"{"note": "sta"#), Vec::<String>::new());
        let qdrant = |before| labels(before, Engine::Qdrant);
        assert_eq!(qdrant(r#"{"mu"#), ["must", "must_not"]);
        assert_eq!(qdrant(r#"{"must": [{"key": "sta"#), ["status"]);
        assert_eq!(qdrant(r#"{"must": [{"key": "id", "range": {"g"#), ["gt", "gte"]);
    }

    #[test]
    fn values_come_out_of_the_type() {
        assert_eq!(values_in_type("enum('new','it''s')", Engine::MySql), ["new", "it's"]);
        let nullable = "Nullable(Enum8('new' = 1, 'paid' = 2))";
        assert_eq!(values_in_type(nullable, Engine::ClickHouse), ["new", "paid"]);
        assert!(values_in_type("varchar(20)", Engine::MySql).is_empty());
    }
}
