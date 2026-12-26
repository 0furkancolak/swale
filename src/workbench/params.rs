//! Parameters such as `:customer_id`, which the person fills in before a query runs. The values travel beside
//! the statement and never become part of its text.

use std::ops::Range;

use super::lexer::{Part, is_word_character, part_at};
use crate::db::Engine;

/// One value per placeholder. None is NULL.
pub type Values = Vec<Option<String>>;

#[derive(Debug, PartialEq, Eq)]
pub struct Prepared {
    /// With the placeholders of the engine.
    pub statement: String,
    /// The parameter behind each placeholder, in order. PostgreSQL has a placeholder per name, the others one per use.
    pub names: Vec<String>,
}

/// Whether the engine takes values beside a statement and Swale sends them.
pub fn has_parameters(engine: Engine) -> bool {
    matches!(engine, Engine::Postgres | Engine::MySql | Engine::Sqlite)
}

/// Each name once, in the order of the text.
pub fn parameter_names(statement: &str, engine: Engine) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for range in find(statement, engine) {
        let name = &statement[range.start + 1..range.end];
        if !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names
}

pub fn prepare(statement: &str, engine: Engine) -> Prepared {
    let mut prepared = Prepared { statement: String::new(), names: Vec::new() };
    let mut copied = 0;
    for range in find(statement, engine) {
        let name = &statement[range.start + 1..range.end];
        prepared.statement += &statement[copied..range.start];
        copied = range.end;
        if engine == Engine::Postgres {
            let known = prepared.names.iter().position(|known| known == name);
            let index = known.unwrap_or_else(|| {
                prepared.names.push(name.to_owned());
                prepared.names.len() - 1
            });
            prepared.statement += &format!("${}", index + 1);
        } else {
            prepared.names.push(name.to_owned());
            prepared.statement.push('?');
        }
    }
    prepared.statement += &statement[copied..];
    prepared
}

/// The places of `:name`. Not `::type`, `:=` or the bounds of a slice such as `[1:n]`.
pub(super) fn find(statement: &str, engine: Engine) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if !has_parameters(engine) {
        return found;
    }
    let mut position = 0;
    while position < statement.len() {
        let (part, range) = part_at(statement, position, engine);
        let before = statement[..position].chars().next_back();
        let can_start = !before.is_some_and(|before| {
            is_word_character(before) || matches!(before, ':' | ')' | ']' | '[' | '"' | '`')
        });
        position = range.end;
        if part != Part::Code || &statement[range.clone()] != ":" || !can_start {
            continue;
        }
        let name = &statement[range.end..];
        if name.starts_with(|first: char| first.is_alphabetic() || first == '_') {
            let length = name.find(|character| !is_word_character(character)).unwrap_or(name.len());
            position = range.end + length;
            found.push(range.start..position);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_parameters_are_found() {
        let statement = "select ':no', a::int, b[1:n], b[:n], /* :no */ \"x:no\" from t where a = :id and b=:ad_ı or c = :id -- :no";
        assert_eq!(parameter_names(statement, Engine::Postgres), ["id", "ad_ı"]);
        assert_eq!(parameter_names("set @a := 1", Engine::MySql), Vec::<String>::new());
    }

    #[test]
    fn each_engine_gets_its_own_placeholders() {
        let statement = "select :a::text, :b where x = :a";
        let postgres = prepare(statement, Engine::Postgres);
        assert_eq!(postgres.statement, "select $1::text, $2 where x = $1");
        assert_eq!(postgres.names, ["a", "b"]);
        let mysql = prepare("select :a, :b where x = :a", Engine::MySql);
        assert_eq!(mysql.statement, "select ?, ? where x = ?");
        assert_eq!(mysql.names, ["a", "b", "a"]);
    }
}
