//! Reads an UPDATE or DELETE that is simple enough to know beforehand which rows it hits.

use anyhow::{Context as _, Result, bail};

use super::{CannotBeKept, why_no_records};
use crate::{
    db::{
        Engine,
        edit::{Dialect as _, SqlSession},
    },
    guard::{Token, read_tokens},
};

/// One UPDATE or DELETE that says with a plain condition which rows it hits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simple {
    /// The name of the table as it is written.
    pub written_table: String,
    /// None for the whole table.
    pub condition: Option<String>,
    /// The condition writes a column as `table.column`.
    pub has_qualified_names: bool,
    /// The columns an UPDATE sets, as they are written. None for a DELETE.
    pub changed_columns: Option<Vec<String>>,
    /// Empties the table without saying how many rows that were.
    pub is_truncate: bool,
}

/// These read other rows, or give another answer when they run again.
const UNCLEAR_WORDS: [&str; 24] = [
    "ALL",
    "ANY",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_ROLE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "DEFAULT",
    "EXISTS",
    "FROM",
    "JOIN",
    "LIMIT",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "ONLY",
    "ORDER",
    "RETURNING",
    "SELECT",
    "TABLE",
    "TABLESAMPLE",
    "USING",
    "VALUES",
    "WITH",
];
/// A parenthesis behind any other word is a call of a function.
const WORDS_BEFORE_PARENTHESES: [&str; 16] = [
    "AND", "BETWEEN", "BY", "CASE", "ELSE", "ILIKE", "IN", "IS", "LIKE", "NOT", "OR", "SET", "THEN", "WHEN",
    "WHERE", "XOR",
];

impl Simple {
    /// Fails with the reason why Swale cannot tell the rows beforehand.
    pub fn read(engine: Engine, text: &str) -> Result<Self> {
        let unclear = |reason: &str| -> anyhow::Error { CannotBeKept::because(reason).into() };
        if !matches!(engine, Engine::Postgres | Engine::MySql | Engine::Sqlite) {
            return Err(unclear(&why_no_records(engine)));
        }
        let mut tokens =
            read_tokens(engine, text).ok_or_else(|| unclear(&tr!("Swale cannot read this statement.")))?;
        while tokens.last().is_some_and(|(token, _)| token.is(';')) {
            tokens.pop();
        }
        if tokens.iter().any(|(token, _)| token.is(';')) {
            return Err(unclear(&tr!("These are several statements at once.")));
        }
        let begins_with = |words: &[&str]| {
            words
                .iter()
                .enumerate()
                .all(|(index, word)| tokens.get(index).is_some_and(|(token, _)| token.is_word(word)))
        };
        if begins_with(&["TRUNCATE"]) {
            return read_truncate(engine, text, &tokens);
        }
        let (table_start, is_update) = if begins_with(&["DELETE", "FROM"]) {
            (2, false)
        } else if begins_with(&["UPDATE"]) {
            (1, true)
        } else {
            return Err(unclear(&tr!("Swale can only undo single rows, and a simple UPDATE or DELETE.")));
        };
        let table_end = end_of_name(&tokens, table_start)
            .ok_or_else(|| unclear(&tr!("Swale cannot tell which table this is.")))?;
        let written_table = between(text, &tokens, table_start, table_end).to_owned();

        let rest = &tokens[table_end..];
        refuse_unclear(rest)?;
        let condition_start = rest.iter().position(|(token, _)| token.is_word("WHERE"));
        let assignments = &rest[..condition_start.unwrap_or(rest.len())];
        let changed_columns = match (is_update, assignments) {
            (true, [(set, _), assignments @ ..]) if set.is_word("SET") => Some(set_columns(assignments)?),
            (false, []) => None,
            _ => return Err(unclear(&tr!("Swale cannot tell which rows this hits."))),
        };
        let condition = match condition_start {
            Some(start) if start + 1 < rest.len() => {
                Some(between(text, &tokens, table_end + start + 1, tokens.len()).to_owned())
            }
            Some(_) => return Err(unclear(&tr!("Swale cannot tell which rows this hits."))),
            None => None,
        };
        let in_condition = condition_start.map_or(&[] as &[_], |start| &rest[start..]);
        Ok(Self {
            written_table,
            condition,
            has_qualified_names: in_condition.iter().any(|(token, _)| token.is('.')),
            changed_columns,
            is_truncate: false,
        })
    }
}

/// The schema and name of a table as the server has them, from how it is written in a statement.
pub async fn find_table(session: &mut impl SqlSession, written_table: &str) -> Result<(String, String)> {
    let engine = session.dialect().engine();
    let parts = name_parts(engine, written_table).context(said!("This table has an unclear name"))?;
    let text = |text: &str| {
        format!(
            "'{}'",
            text.replace('\\', if engine == Engine::MySql { "\\\\" } else { "\\" }).replace('\'', "''")
        )
    };
    let question = match (engine, parts.as_slice()) {
        (Engine::Postgres, _) => format!(
            "SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE c.oid = to_regclass({})",
            text(written_table)
        ),
        (Engine::MySql, [name]) => format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES
                 WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = {}",
            text(name)
        ),
        (Engine::MySql, [schema, name]) => format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME FROM information_schema.TABLES
                 WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}",
            text(schema),
            text(name)
        ),
        (_, [name]) => {
            format!(
                "SELECT 'main', name FROM sqlite_schema WHERE type = 'table' AND lower(name) = lower({})",
                text(name)
            )
        }
        (_, [schema, name]) => format!(
            "SELECT schema, name FROM pragma_table_list WHERE lower(schema) = lower({}) AND lower(name) = lower({})",
            text(schema),
            text(name)
        ),
        _ => bail!(CannotBeKept::because(tr!("Swale cannot tell which table this is."))),
    };
    let found = session.rows(&question).await?;
    match found.as_slice() {
        [row] => match row.as_slice() {
            [Some(schema), Some(name)] => Ok((schema.clone(), name.clone())),
            _ => bail!(said!("The server left out the name of the table")),
        },
        _ => {
            bail!(CannotBeKept::because(tr!("Swale cannot find the table %{written_table}.", written_table)))
        }
    }
}

/// `ALTER TABLE name DROP COLUMN name` and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedColumn {
    /// The name of the table as it is written.
    pub written_table: String,
    /// As the server has it.
    pub column: String,
}

impl DroppedColumn {
    /// None for every other statement, also for one that drops more.
    pub fn read(engine: Engine, text: &str) -> Option<Self> {
        let mut tokens = read_tokens(engine, text)?;
        while tokens.last().is_some_and(|(token, _)| token.is(';')) {
            tokens.pop();
        }
        let is_at =
            |index: usize, word: &str| tokens.get(index).is_some_and(|(token, _)| token.is_word(word));
        if !is_at(0, "ALTER") || !is_at(1, "TABLE") {
            return None;
        }
        let table_end = end_of_name(&tokens, 2)?;
        if !is_at(table_end, "DROP") || !is_at(table_end + 1, "COLUMN") {
            return None;
        }
        let column = match tokens.get(table_end + 2..)? {
            [(token, source)] => (token, *source),
            [(token, source), (last, _)] if last.is_word("RESTRICT") => (token, *source),
            _ => return None,
        };
        let column = match column {
            (Token::Name(name), _) => name.clone(),
            (Token::Word(_), source) if engine == Engine::Postgres => source.to_lowercase(),
            (Token::Word(_), source) => source.to_owned(),
            _ => return None,
        };
        Some(Self { written_table: between(text, &tokens, 2, table_end).to_owned(), column })
    }
}

/// `TRUNCATE [TABLE] name`, and nothing that empties other tables or starts a counter again.
fn read_truncate(engine: Engine, text: &str, tokens: &Tokens) -> Result<Simple> {
    let start = if tokens.get(1).is_some_and(|(token, _)| token.is_word("TABLE")) { 2 } else { 1 };
    let end = end_of_name(tokens, start)
        .ok_or_else(|| CannotBeKept::because(tr!("Swale cannot tell which table this is.")))?;
    let rest: Vec<&Token> = tokens[end..].iter().map(|(token, _)| token).collect();
    let is_plain = match rest.as_slice() {
        [] => true,
        [word] => word.is_word("RESTRICT"),
        [first, second] => first.is_word("CONTINUE") && second.is_word("IDENTITY"),
        _ => false,
    };
    if !is_plain || engine == Engine::Sqlite {
        bail!(CannotBeKept::because(tr!("It empties more than the rows of one table.")));
    }
    Ok(Simple {
        written_table: between(text, tokens, start, end).to_owned(),
        condition: None,
        has_qualified_names: false,
        changed_columns: None,
        is_truncate: true,
    })
}

type Tokens<'a> = [(Token, &'a str)];

/// Where a name with dots ends.
pub(super) fn end_of_name(tokens: &Tokens, start: usize) -> Option<usize> {
    let is_name = |index: usize| matches!(tokens.get(index), Some((Token::Word(_) | Token::Name(_), _)));
    let mut end = start;
    loop {
        if !is_name(end) {
            return None;
        }
        end += 1;
        if !tokens.get(end).is_some_and(|(token, _)| token.is('.')) {
            return Some(end);
        }
        end += 1;
    }
}

/// The text from one token up to another, with everything that stands between them.
pub(super) fn between<'a>(text: &'a str, tokens: &Tokens<'a>, start: usize, end: usize) -> &'a str {
    let place = |part: &str| part.as_ptr() as usize - text.as_ptr() as usize;
    let last = tokens[end - 1].1;
    &text[place(tokens[start].1)..place(last) + last.len()]
}

fn refuse_unclear(tokens: &Tokens) -> Result<()> {
    for (index, (token, source)) in tokens.iter().enumerate() {
        let is_followed_by_parenthesis = tokens.get(index + 1).is_some_and(|(next, _)| next.is('('));
        match token {
            Token::Word(word) if UNCLEAR_WORDS.contains(&word.as_str()) => {
                bail!(CannotBeKept::because(tr!(
                    "Swale cannot tell beforehand which rows it hits, because of %{word}.",
                    word
                )));
            }
            Token::Word(word)
                if is_followed_by_parenthesis && !WORDS_BEFORE_PARENTHESES.contains(&word.as_str()) =>
            {
                bail!(CannotBeKept::because(tr!(
                    "It calls the function %{source}, which can do more than Swale sees.",
                    source
                )));
            }
            Token::Name(_) if is_followed_by_parenthesis => {
                bail!(CannotBeKept::because(tr!(
                    "It calls the function %{source}, which can do more than Swale sees.",
                    source
                )));
            }
            // Variables, which can change while the statement runs.
            Token::Symbol('@' | '$' | '?') => {
                bail!(CannotBeKept::because(tr!("It uses a variable, whose value Swale does not know.")));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The names in `a = 1, b = c`. Refuses what sets several at once.
fn set_columns(assignments: &Tokens) -> Result<Vec<String>> {
    let mut depth = 0_usize;
    let mut parts: Vec<Vec<&Token>> = vec![Vec::new()];
    for (token, _) in assignments {
        match token {
            Token::Symbol('(') => depth += 1,
            Token::Symbol(')') => depth = depth.saturating_sub(1),
            Token::Symbol(',') if depth == 0 => {
                parts.push(Vec::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut().context("There is always a last part")?.push(token);
    }
    let names = parts.iter().map(|part| match part.as_slice() {
        [Token::Word(name) | Token::Name(name), equals, _, ..] if equals.is('=') => Ok(name.clone()),
        _ => Err(CannotBeKept::because(tr!("Swale cannot tell which columns this changes.")).into()),
    });
    names.collect()
}

pub(super) fn name_parts(engine: Engine, written: &str) -> Option<Vec<String>> {
    let tokens = read_tokens(engine, written)?;
    let names = tokens.iter().filter(|(token, _)| !token.is('.')).map(|(token, source)| match token {
        // The word itself is in capitals.
        Token::Word(_) => Some((*source).to_owned()),
        Token::Name(name) => Some(name.clone()),
        _ => None,
    });
    names.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Simple> {
        Simple::read(Engine::Postgres, text)
    }

    #[test]
    fn a_simple_statement_says_what_it_hits() {
        let update =
            read("UPDATE shop.\"Orders\" SET total = total * 2, note = 'a, b' WHERE id IN (1, 2) -- mine\n;")
                .unwrap();
        assert_eq!(update.written_table, "shop.\"Orders\"");
        assert_eq!(update.condition.as_deref(), Some("id IN (1, 2)"));
        assert_eq!(update.changed_columns.unwrap(), ["TOTAL", "NOTE"]);
        let delete = read("delete from orders where orders.id = 7").unwrap();
        assert_eq!((delete.condition.as_deref(), delete.has_qualified_names), (Some("orders.id = 7"), true));
        assert_eq!(read("DELETE FROM orders").unwrap().condition, None);
        let truncate = read("truncate table shop.orders;").unwrap();
        assert_eq!((truncate.written_table.as_str(), truncate.is_truncate), ("shop.orders", true));
    }

    #[test]
    fn only_a_single_dropped_column_is_understood() {
        let read = |text| DroppedColumn::read(Engine::Postgres, text);
        let dropped = read("alter table shop.\"Orders\" drop column Note;").unwrap();
        assert_eq!((dropped.written_table.as_str(), dropped.column.as_str()), ("shop.\"Orders\"", "note"));
        assert_eq!(read("ALTER TABLE a DROP COLUMN \"B\" RESTRICT").unwrap().column, "B");
        for text in [
            "ALTER TABLE a DROP COLUMN b CASCADE",
            "ALTER TABLE a DROP COLUMN b, DROP COLUMN c",
            "ALTER TABLE a DROP COLUMN IF EXISTS b",
            "ALTER TABLE a DROP COLUMN b; DROP TABLE a",
            "ALTER TABLE a DROP CONSTRAINT b",
            "ALTER TABLE ONLY a DROP COLUMN b",
            "ALTER TABLE a DROP COLUMN",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for text in [
            "DELETE FROM orders WHERE id IN (SELECT id FROM old)",
            "UPDATE orders SET total = 1 FROM customers WHERE true",
            "UPDATE orders SET total = random()",
            "UPDATE orders SET note = \"mine\"(1) WHERE id = 1",
            "UPDATE orders SET (a, b) = (1, 2)",
            "UPDATE orders AS o SET a = 1",
            "DELETE FROM ONLY orders",
            "DELETE FROM orders USING customers",
            "DELETE FROM orders WHERE created < CURRENT_DATE",
            "DELETE FROM orders; DELETE FROM customers",
            "WITH gone AS (DELETE FROM orders RETURNING *) SELECT 1",
            "DO $$ BEGIN DELETE FROM orders; END $$",
            "TRUNCATE orders CASCADE",
            "TRUNCATE orders, customers",
            "TRUNCATE orders RESTART IDENTITY",
            "INSERT INTO orders VALUES (1)",
            "DELETE FROM orders WHERE",
            "",
        ] {
            let error = read(text).expect_err(text);
            assert!(error.is::<CannotBeKept>(), "{text}: {error:#}");
        }
        assert!(Simple::read(Engine::ClickHouse, "DELETE FROM a WHERE b = 1").is_err());
        assert!(Simple::read(Engine::MySql, "DELETE FROM a WHERE b = @c").is_err());
    }
}
