//! What a person wants to be set in every session of a connection, written as SET statements.
//!
//! Only settings from a list are taken, so nothing here can write, run a function or undo what makes a session
//! read-only. They reach every connection to the server, also the ones that change data: the same words must not
//! name one table while reading and another while writing.

use anyhow::{Context as _, Result, bail, ensure};

use crate::db::Engine;

const POSTGRES_NAMES: [&str; 6] =
    ["search_path", "timezone", "role", "datestyle", "intervalstyle", "work_mem"];
const MYSQL_NAMES: [&str; 3] = ["time_zone", "lc_time_names", "group_concat_max_len"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setting {
    name: String,
    values: Vec<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Value {
    text: String,
    is_quoted: bool,
}

pub fn has_settings(engine: Engine) -> bool {
    matches!(engine, Engine::Postgres | Engine::MySql)
}

/// Reads `SET search_path = shop; SET TIME ZONE 'UTC'`.
pub fn parse(engine: Engine, text: &str) -> Result<Vec<Setting>> {
    let statements = split_outside_quotes(text, ';')?;
    let statements = statements.iter().map(|statement| statement.trim());
    statements.filter(|statement| !statement.is_empty()).map(|one| parse_one(engine, one)).collect()
}

fn parse_one(engine: Engine, statement: &str) -> Result<Setting> {
    let rest = after_word(statement, "SET").with_context(|| {
        tr!(
            "Only settings can run after connecting, such as SET timezone = 'UTC', not: %{statement}",
            statement
        )
    })?;
    let rest = after_word(rest, "SESSION").unwrap_or(rest);
    let (name, value) = if let Some(value) = after_word(rest, "TIME ZONE") {
        ("timezone".to_owned(), value)
    } else if let Some(value) = after_word(rest, "ROLE").filter(|_| engine == Engine::Postgres) {
        ("role".to_owned(), value.trim_start_matches(['=', ' ']))
    } else {
        let end = rest.find(|character: char| character.is_whitespace() || character == '=');
        let (name, value) =
            rest.split_at(end.with_context(|| said!("The value is missing: %{statement}", statement))?);
        let value = value.trim_start();
        let value = value.strip_prefix('=').or_else(|| after_word(value, "TO"));
        (name.to_lowercase(), value.with_context(|| said!("The value is missing: %{statement}", statement))?)
    };
    ensure!(is_known(engine, &name), said!("Swale does not set %{name} after connecting", name));
    let values = split_outside_quotes(value, ',')?;
    let values = values.iter().map(|value| parse_value(value.trim())).collect::<Result<Vec<_>>>()?;
    ensure!(
        values.len() == 1 || name == "search_path" || name == "datestyle",
        said!("%{name} has one value", name)
    );
    Ok(Setting { name, values })
}

/// A name with a dot belongs to an extension or to the program of the person, such as the tenant for row security.
fn is_known(engine: Engine, name: &str) -> bool {
    let is_name = |text: &str| {
        !text.is_empty()
            && text.chars().all(|character| character.is_ascii_alphanumeric() || character == '_')
    };
    match engine {
        Engine::Postgres => {
            let is_custom = name.split_once('.').is_some_and(|(owner, key)| is_name(owner) && is_name(key));
            POSTGRES_NAMES.contains(&name) || is_custom
        }
        Engine::MySql => MYSQL_NAMES.contains(&name) || name.strip_prefix('@').is_some_and(is_name),
        _ => false,
    }
}

fn parse_value(text: &str) -> Result<Value> {
    for quote in ['\'', '"'] {
        if let Some(inner) = text.strip_prefix(quote).and_then(|rest| rest.strip_suffix(quote)) {
            let doubled = quote.to_string().repeat(2);
            // A backslash means something else on every server and in every mode.
            let is_plain = !inner.replace(&doubled, "").contains(quote) && !inner.contains('\\');
            ensure!(is_plain && !inner.contains('\0'), said!("Swale cannot read the value %{text}", text));
            return Ok(Value { text: inner.replace(&doubled, &quote.to_string()), is_quoted: true });
        }
    }
    let is_word = |character: char| character.is_ascii_alphanumeric() || "_.+-/:$".contains(character);
    if text.is_empty() || !text.chars().all(is_word) {
        bail!(said!("Swale cannot read the value %{text}. Put it in quotes", text));
    }
    Ok(Value { text: text.to_owned(), is_quoted: false })
}

/// The rest of the text when it starts with these words.
fn after_word<'text>(text: &'text str, words: &str) -> Option<&'text str> {
    let text = text.trim_start();
    let (start, rest) = text.split_at_checked(words.len())?;
    let ends = rest.is_empty() || rest.starts_with(|next: char| !next.is_alphanumeric() && next != '_');
    (start.eq_ignore_ascii_case(words) && ends).then(|| rest.trim_start())
}

fn split_outside_quotes(text: &str, separator: char) -> Result<Vec<String>> {
    let mut parts = vec![String::new()];
    let mut open_quote = None;
    for character in text.chars() {
        match open_quote {
            Some(quote) if quote == character => open_quote = None,
            None if character == '\'' || character == '"' => open_quote = Some(character),
            None if character == separator => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut().context("There is always a part")?.push(character);
    }
    ensure!(open_quote.is_none(), said!("A quote is not closed"));
    Ok(parts)
}

/// For the `options` that PostgreSQL reads while a session starts. A pooler that shares sessions refuses them,
/// where a SET would change the sessions of other programs.
pub fn as_postgres_options(settings: &[Setting]) -> String {
    let options = settings.iter().map(|setting| {
        let is_list = setting.values.len() > 1 || setting.name == "search_path";
        let values = setting.values.iter().map(|value| {
            // In a list the quotes tell a name with a comma from two names.
            if is_list && value.is_quoted {
                format!("\"{}\"", value.text.replace('"', "\"\""))
            } else {
                value.text.clone()
            }
        });
        let value = values.collect::<Vec<_>>().join(",");
        let mut escaped = String::new();
        for character in value.chars() {
            if character.is_whitespace() || character == '\\' {
                escaped.push('\\');
            }
            escaped.push(character);
        }
        format!("-c {}={escaped}", setting.name)
    });
    options.collect::<Vec<_>>().join(" ")
}

pub fn as_mysql_statements(settings: &[Setting]) -> Vec<String> {
    let statement = |setting: &Setting| {
        let scope = if setting.name.starts_with('@') { "" } else { "SESSION " };
        let values = setting.values.iter().map(|value| {
            let is_number = value.text.parse::<u64>().is_ok() && !value.is_quoted;
            if is_number { value.text.clone() } else { format!("'{}'", value.text.replace('\'', "''")) }
        });
        format!("SET {scope}{} = {}", setting.name, values.collect::<Vec<_>>().join(", "))
    };
    settings.iter().map(statement).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_reach_postgres_as_options() {
        let options = |text: &str| as_postgres_options(&parse(Engine::Postgres, text).unwrap());
        assert_eq!(options("set search_path to shop, public;"), "-c search_path=shop,public");
        assert_eq!(
            options("SET search_path = 'a,b', \"My \"\"Shop\""),
            r#"-c search_path="a,b","My\ ""Shop""#
        );
        assert_eq!(
            options(
                "SET TIME ZONE 'Europe/Istanbul'; SET SESSION role = reader; set app.tenant = 'it''s; 7'"
            ),
            r"-c timezone=Europe/Istanbul -c role=reader -c app.tenant=it's;\ 7"
        );
        assert_eq!(options("set role reader"), "-c role=reader");
        assert_eq!(options(" ; "), "");
    }

    #[test]
    fn settings_reach_mysql_as_statements() {
        let statements = |text: &str| as_mysql_statements(&parse(Engine::MySql, text).unwrap());
        assert_eq!(
            statements("set time_zone = '+03:00'; SET @tenant = 7; set session group_concat_max_len = 4096"),
            [
                "SET SESSION time_zone = '+03:00'",
                "SET @tenant = 7",
                "SET SESSION group_concat_max_len = 4096"
            ]
        );
    }

    #[test]
    fn nothing_but_known_settings_is_taken() {
        for text in [
            "delete from orders",
            "select set_config('transaction_read_only', 'off', false)",
            "set transaction read write",
            "set transaction_read_only = off",
            "set default_transaction_read_only = off",
            "set session characteristics as transaction read write",
            "set session authorization postgres",
            "set session_replication_role = replica",
            "set statement_timeout = 0",
            "set search_path = shop; drop table orders",
            "set search_path = (select 'shop')",
            "set search_path = shop -- note",
            "set search_path = 'shop",
            "set search_path = 'a\\'",
            "set app.tenant = 1 -c default_transaction_read_only=off",
            "set timezone",
            "setsearch_path = shop",
            "reset all",
        ] {
            assert!(parse(Engine::Postgres, text).is_err(), "{text}");
        }
        for text in [
            "set sql_mode = ''",
            "set global time_zone = '+00:00'",
            "set @@global.time_zone = '+00:00'",
            "set time_zone = '+00:00', global read_only = 0",
            "set transaction_read_only = 0",
            "set @a = 1, @b = 2",
            "set @a = sleep(5)",
            "set @a = 'x\\'",
        ] {
            assert!(parse(Engine::MySql, text).is_err(), "{text}");
        }
        assert!(parse(Engine::Redis, "set a = 1").is_err());
    }
}
