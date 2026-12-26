//! What the word at the cursor could become: names from the database, functions and keywords.
//!
//! shortcut: it reads words, not grammar, so names from subqueries are unknown. A real SQL parser is the next
//! step if that is missed.

use crate::{
    db::Engine,
    schema::{Schema, SchemaTable},
};

const MAX_SUGGESTIONS: usize = 50;

const KEYWORDS: &[&str] = &[
    "select",
    "from",
    "where",
    "and",
    "or",
    "not",
    "in",
    "is",
    "null",
    "like",
    "between",
    "exists",
    "join",
    "left",
    "right",
    "inner",
    "outer",
    "full",
    "cross",
    "lateral",
    "on",
    "using",
    "group",
    "by",
    "order",
    "asc",
    "desc",
    "nulls",
    "first",
    "last",
    "having",
    "limit",
    "offset",
    "distinct",
    "as",
    "with",
    "recursive",
    "union",
    "all",
    "intersect",
    "except",
    "case",
    "when",
    "then",
    "else",
    "end",
    "over",
    "partition",
    "window",
    "filter",
    "true",
    "false",
    "interval",
    "explain",
    "analyze",
    "show",
    "values",
    "insert",
    "into",
    "update",
    "set",
    "delete",
    "create",
    "table",
    "index",
    "alter",
    "drop",
];

const FUNCTIONS: &[&str] = &[
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "coalesce",
    "nullif",
    "lower",
    "upper",
    "length",
    "trim",
    "substring",
    "replace",
    "concat",
    "round",
    "floor",
    "ceil",
    "abs",
    "now",
    "cast",
    "row_number",
    "rank",
    "dense_rank",
    "lag",
    "lead",
    "first_value",
    "last_value",
];

const POSTGRES_WORDS: &[&str] = &[
    "ilike",
    "returning",
    "materialized",
    "date_trunc",
    "extract",
    "age",
    "to_char",
    "string_agg",
    "array_agg",
    "jsonb_agg",
    "jsonb_build_object",
    "json_agg",
    "unnest",
    "generate_series",
    "greatest",
    "least",
    "random",
];
const MYSQL_WORDS: &[&str] = &[
    "ifnull",
    "group_concat",
    "date_format",
    "datediff",
    "timestampdiff",
    "date_add",
    "date_sub",
    "curdate",
    "json_extract",
    "describe",
    "rlike",
    "greatest",
    "least",
    "rand",
];
const CLICKHOUSE_WORDS: &[&str] = &[
    "prewhere",
    "final",
    "sample",
    "format",
    "settings",
    "array",
    "uniq",
    "uniqExact",
    "quantile",
    "argMax",
    "argMin",
    "groupArray",
    "countIf",
    "sumIf",
    "toDate",
    "toDateTime",
    "toStartOfHour",
    "toStartOfDay",
    "toStartOfMonth",
    "formatDateTime",
    "arrayJoin",
    "ilike",
];
const SQLITE_WORDS: &[&str] = &[
    "glob",
    "regexp",
    "pragma",
    "ifnull",
    "iif",
    "instr",
    "printf",
    "group_concat",
    "date",
    "time",
    "datetime",
    "julianday",
    "strftime",
    "unixepoch",
    "json_extract",
    "json_each",
    "json_group_array",
    "typeof",
    "random",
    "rowid",
    "sqlite_master",
];
const SQLSERVER_WORDS: &[&str] = &[
    "top",
    "fetch",
    "next",
    "rows",
    "only",
    "apply",
    "pivot",
    "declare",
    "isnull",
    "iif",
    "len",
    "charindex",
    "patindex",
    "format",
    "string_agg",
    "getdate",
    "sysutcdatetime",
    "dateadd",
    "datediff",
    "datepart",
    "eomonth",
    "try_cast",
    "try_convert",
    "convert",
    "json_value",
    "openjson",
    "newid",
];
const REDIS_COMMANDS: &[&str] = &[
    "GET",
    "MGET",
    "STRLEN",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "SCAN",
    "KEYS",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HSCAN",
    "LRANGE",
    "LLEN",
    "LINDEX",
    "SMEMBERS",
    "SCARD",
    "SISMEMBER",
    "SSCAN",
    "ZRANGE",
    "ZCARD",
    "ZSCORE",
    "ZRANGEBYSCORE",
    "XRANGE",
    "XLEN",
    "XINFO",
    "OBJECT",
    "MEMORY",
    "DBSIZE",
    "INFO",
    "SLOWLOG",
    "CLIENT",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub label: String,
    /// Differs from the label when the name has to be quoted.
    pub inserted: String,
    pub detail: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Suggestions {
    /// The word to replace starts here and ends at the cursor.
    pub word_start: usize,
    pub list: Vec<Suggestion>,
}

pub fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

pub fn suggest(text: &str, cursor: usize, engine: Engine, schema: &Schema) -> Suggestions {
    let before = &text[..cursor];
    let word_start = before.trim_end_matches(is_word_character).len();
    let word = &before[word_start..];
    let mut candidates = match engine {
        Engine::Qdrant | Engine::MongoDb | Engine::Cassandra | Engine::Elasticsearch => {
            return Suggestions::default();
        }
        Engine::Redis => {
            let line_start = before.rfind('\n').map_or(0, |line_end| line_end + 1);
            let is_command = !word.is_empty() && before[line_start..word_start].trim().is_empty();
            if is_command { words(REDIS_COMMANDS, "command") } else { Vec::new() }
        }
        Engine::Postgres | Engine::MySql | Engine::ClickHouse | Engine::Sqlite | Engine::SqlServer => {
            let Some(preceding) = tokens(&text[..word_start]) else { return Suggestions::default() };
            let statement = statement_around(text, word_start, cursor);
            let names = names_expected(&preceding, &statement, engine, schema);
            match names {
                Some(names) => names,
                // A menu after every space would take the Enter that ends a line.
                None if word.is_empty() => Vec::new(),
                None => names_and_words(&statement, engine, schema),
            }
        }
    };

    // Enter then ends the line, and does not accept what is already there.
    let is_complete = candidates.iter().any(|candidate| candidate.label.eq_ignore_ascii_case(word));
    if is_complete && !word.is_empty() {
        return Suggestions::default();
    }
    let lowercase_word = word.to_lowercase();
    candidates.retain(|candidate| candidate.label.to_lowercase().starts_with(&lowercase_word));
    candidates.truncate(MAX_SUGGESTIONS);
    let is_shouting = word.chars().any(char::is_uppercase) && !word.chars().any(char::is_lowercase);
    if is_shouting {
        candidates.iter_mut().filter(|candidate| candidate.detail == "keyword").for_each(|keyword| {
            keyword.label.make_ascii_uppercase();
            keyword.inserted.make_ascii_uppercase();
        });
    }
    Suggestions { word_start, list: candidates }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    /// A quoted name, without its quotes.
    Quoted(String),
    Text,
    Symbol(char),
}

impl Token {
    fn is_keyword(&self, keywords: &[&str]) -> bool {
        matches!(self, Self::Word(word) if keywords.iter().any(|keyword| word.eq_ignore_ascii_case(keyword)))
    }

    fn name(&self) -> Option<&str> {
        match self {
            Self::Word(name) | Self::Quoted(name) => Some(name),
            Self::Text | Self::Symbol(_) => None,
        }
    }
}

/// None when the text ends inside a string, a quoted name or a comment.
fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        if let Some(comment) = rest.strip_prefix("--") {
            rest = &comment[comment.find('\n')?..];
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = &comment[comment.find("*/")? + 2..];
        } else if matches!(character, '\'' | '"' | '`') {
            let content = &rest[1..];
            let end = content.find(character)?;
            tokens.push(if character == '\'' {
                Token::Text
            } else {
                Token::Quoted(content[..end].to_owned())
            });
            rest = &content[end + 1..];
        } else if is_word_character(character) {
            let after = rest.trim_start_matches(is_word_character);
            tokens.push(Token::Word(rest[..rest.len() - after.len()].to_owned()));
            rest = after;
        } else {
            if !character.is_whitespace() {
                tokens.push(Token::Symbol(character));
            }
            rest = &rest[character.len_utf8()..];
        }
    }
    Some(tokens)
}

/// The words of the statement being written, without the unfinished one at the cursor.
fn statement_around(text: &str, word_start: usize, cursor: usize) -> Vec<Token> {
    let is_end = |token: &Token| *token == Token::Symbol(';');
    let before = tokens(&text[..word_start]).unwrap_or_default();
    let after = tokens(&text[cursor..]).unwrap_or_default();
    let before = before.rsplit(is_end).next().unwrap_or_default();
    let after = after.split(is_end).next().unwrap_or_default();
    [before, after].concat()
}

struct Mention<'a> {
    table: &'a SchemaTable,
    alias: Option<String>,
}

/// Where only a name can follow: after a dot, FROM and the like.
fn names_expected(
    preceding: &[Token],
    statement: &[Token],
    engine: Engine,
    schema: &Schema,
) -> Option<Vec<Suggestion>> {
    if let [.., qualifier, Token::Symbol('.')] = preceding {
        let Some(qualifier) = qualifier.name() else { return Some(Vec::new()) };
        let mentioned = mentions(statement, schema).into_iter().find(|mention| mention.is_called(qualifier));
        if let Some(mention) = mentioned {
            return Some(columns(mention.table, engine));
        }
        let in_schema = schema.tables.iter().filter(|table| table.schema.eq_ignore_ascii_case(qualifier));
        return Some(in_schema.map(|table| table_suggestion(table, engine)).collect());
    }
    let is_table_next = preceding.last()?.is_keyword(&["from", "join", "into", "update", "table"]);
    is_table_next.then(|| schema.tables.iter().map(|table| table_suggestion(table, engine)).collect())
}

fn names_and_words(statement: &[Token], engine: Engine, schema: &Schema) -> Vec<Suggestion> {
    let mentions = mentions(statement, schema);
    let columns = mentions.iter().flat_map(|mention| columns(mention.table, engine));
    let aliases = mentions.iter().filter_map(|mention| {
        let alias = mention.alias.clone()?;
        Some(Suggestion { inserted: alias.clone(), label: alias, detail: mention.table.name.clone() })
    });
    let tables = schema.tables.iter().map(|table| table_suggestion(table, engine));
    columns
        .chain(aliases)
        .chain(words(KEYWORDS, "keyword"))
        .chain(words(FUNCTIONS, "function"))
        .chain(words(engine_words(engine), engine.label()))
        .chain(tables)
        .collect()
}

impl Mention<'_> {
    fn is_called(&self, name: &str) -> bool {
        let called = self.alias.as_deref().unwrap_or(&self.table.name);
        called.eq_ignore_ascii_case(name)
    }
}

/// The tables a statement reads: the names after FROM and JOIN, and after the commas between them.
fn mentions<'a>(statement: &[Token], schema: &'a Schema) -> Vec<Mention<'a>> {
    let mut mentions = Vec::new();
    let mut is_in_from = false;
    for (index, token) in statement.iter().enumerate() {
        let starts_table = token.is_keyword(&["from", "join", "update", "into"]);
        if starts_table {
            is_in_from = true;
        } else if token.is_keyword(&["where", "on", "using", "group", "order", "limit", "set", "select"]) {
            is_in_from = false;
        }
        let is_next_in_list = is_in_from && *token == Token::Symbol(',');
        if starts_table || is_next_in_list {
            mentions.extend(mention(&statement[index + 1..], schema));
        }
    }
    mentions
}

fn mention<'a>(after: &[Token], schema: &'a Schema) -> Option<Mention<'a>> {
    let (schema_name, name, rest) = match after {
        [schema_name, Token::Symbol('.'), name, rest @ ..] => (Some(schema_name.name()?), name.name()?, rest),
        [name, rest @ ..] => (None, name.name()?, rest),
        [] => return None,
    };
    let is_table = |table: &&SchemaTable| {
        let is_schema = schema_name.is_none_or(|schema_name| table.schema.eq_ignore_ascii_case(schema_name));
        is_schema && table.name.eq_ignore_ascii_case(name)
    };
    let table = schema.tables.iter().find(is_table)?;
    let alias = match rest {
        [as_word, alias, ..] if as_word.is_keyword(&["as"]) => alias.name(),
        [alias, ..] if !alias.is_keyword(KEYWORDS) => alias.name(),
        _ => None,
    };
    Some(Mention { table, alias: alias.map(str::to_owned) })
}

fn engine_words(engine: Engine) -> &'static [&'static str] {
    match engine {
        Engine::Postgres => POSTGRES_WORDS,
        Engine::MySql => MYSQL_WORDS,
        Engine::ClickHouse => CLICKHOUSE_WORDS,
        Engine::Sqlite => SQLITE_WORDS,
        Engine::SqlServer => SQLSERVER_WORDS,
        Engine::Redis | Engine::Qdrant | Engine::MongoDb | Engine::Cassandra | Engine::Elasticsearch => &[],
    }
}

fn words(words: &[&str], detail: &str) -> Vec<Suggestion> {
    let suggestion =
        |word: &&str| Suggestion { label: (*word).into(), inserted: (*word).into(), detail: detail.into() };
    words.iter().map(suggestion).collect()
}

fn columns(table: &SchemaTable, engine: Engine) -> Vec<Suggestion> {
    let suggestion = |column: &crate::schema::SchemaColumn| Suggestion {
        label: column.name.clone(),
        inserted: quote_if_needed(&column.name, engine),
        detail: column.data_type.clone(),
    };
    table.columns.iter().map(suggestion).collect()
}

fn table_suggestion(table: &SchemaTable, engine: Engine) -> Suggestion {
    Suggestion {
        label: table.name.clone(),
        inserted: quote_if_needed(&table.name, engine),
        detail: table.schema.clone(),
    }
}

fn quote_if_needed(name: &str, engine: Engine) -> String {
    let starts_like_a_name = name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_');
    // PostgreSQL reads an unquoted name in lowercase.
    let is_plain = |character: char| {
        let is_letter = match engine {
            Engine::Postgres => character.is_ascii_lowercase(),
            _ => character.is_ascii_alphabetic(),
        };
        is_letter || character.is_ascii_digit() || character == '_'
    };
    if starts_like_a_name && name.chars().all(is_plain) && !KEYWORDS.contains(&name) {
        return name.to_owned();
    }
    let quote = match engine {
        Engine::MySql | Engine::ClickHouse => '`',
        _ => '"',
    };
    let escaped = name.replace(quote, &format!("{quote}{quote}"));
    format!("{quote}{escaped}{quote}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::SchemaColumn;

    fn table(schema: &str, name: &str, columns: &[&str]) -> SchemaTable {
        let column = |name: &&str| SchemaColumn { name: (*name).into(), data_type: "text".into() };
        SchemaTable {
            schema: schema.into(),
            name: name.into(),
            columns: columns.iter().map(column).collect(),
        }
    }

    /// Suggestions at the "|".
    fn labels(text: &str) -> Vec<String> {
        let schema = Schema {
            tables: vec![
                table("public", "orders", &["id", "status", "customer_id"]),
                table("public", "customers", &["id", "name", "City"]),
                table("audit", "events", &["at"]),
            ],
            is_cut: false,
        };
        let cursor = text.find('|').unwrap();
        let suggestions = suggest(&text.replace('|', ""), cursor, Engine::Postgres, &schema);
        suggestions.list.into_iter().map(|suggestion| suggestion.inserted).collect()
    }

    #[test]
    fn knows_the_columns_of_the_tables_in_the_statement() {
        assert_eq!(labels("select sta| from orders"), ["status"]);
        assert_eq!(labels("select o.| from public.orders as o"), ["id", "status", "customer_id"]);
        assert_eq!(labels("select c.c| from orders o, customers c"), ["\"City\""]);
        assert_eq!(labels("select o.x| from orders"), Vec::<String>::new());
        assert_eq!(labels("select 1 from customers; select sta| from orders"), ["status"]);
    }

    #[test]
    fn offers_tables_after_from_and_keywords_at_the_start() {
        assert_eq!(labels("select * from |"), ["orders", "customers", "events"]);
        assert_eq!(labels("select * from audit.|"), ["events"]);
        assert_eq!(labels("sel|"), ["select"]);
        assert_eq!(labels("select |"), Vec::<String>::new());
        assert_eq!(labels("SEL|"), ["SELECT"]);
    }

    #[test]
    fn stays_quiet_in_strings_comments_and_after_a_whole_word() {
        for text in ["select 'sta|", "-- sta|", "/* sta| */", "select status| from orders", "select \"sta|"] {
            assert_eq!(labels(text), Vec::<String>::new(), "{text}");
        }
        // A quote or a comment further down does not count.
        assert_eq!(labels("select sta| from orders where status = 'it"), Vec::<String>::new());
        assert_eq!(labels("select 'ğ', sta| from orders"), ["status"]);
    }
}
