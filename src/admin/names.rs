//! Quoting for the engines that administration knows.

use crate::db::{Engine, mysql, sql};

pub fn identifier(engine: Engine, name: &str) -> String {
    match engine {
        Engine::MySql => mysql::quote_identifier(name),
        _ => sql::quote_identifier(name),
    }
}

pub fn literal(engine: Engine, value: &str) -> String {
    match engine {
        Engine::MySql => mysql::quote_literal(value),
        _ => sql::quote_literal(value),
    }
}

/// `schema.name`, or only the name without a schema.
pub fn qualified(engine: Engine, schema: &str, name: &str) -> String {
    if schema.is_empty() {
        return identifier(engine, name);
    }
    format!("{}.{}", identifier(engine, schema), identifier(engine, name))
}
