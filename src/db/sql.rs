//! Quoting for statements built from names and values that came from the server.

use super::Engine;

pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn quote_literal(value: &str) -> String {
    let quoted = value.replace('\'', "''");
    if quoted.contains('\\') {
        // An E string reads backslashes the same way whatever standard_conforming_strings says.
        format!("E'{}'", quoted.replace('\\', "\\\\"))
    } else {
        format!("'{quoted}'")
    }
}

/// A name as this engine writes it, for those that speak SQL.
pub fn name_for(engine: Engine, name: &str) -> String {
    match engine {
        Engine::MySql => format!("`{}`", name.replace('`', "``")),
        // A backslash is special between the backticks of ClickHouse.
        Engine::ClickHouse => format!("`{}`", name.replace('\\', "\\\\").replace('`', "\\`")),
        Engine::SqlServer => format!("[{}]", name.replace(']', "]]")),
        _ => quote_identifier(name),
    }
}

/// A value as text, which the server turns into the type of the column it is compared with.
pub fn value_for(engine: Engine, value: &str) -> String {
    match engine {
        Engine::MySql | Engine::ClickHouse => {
            format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
        }
        Engine::Postgres => quote_literal(value),
        Engine::SqlServer => format!("N'{}'", value.replace('\'', "''")),
        // A backslash means itself in the text of standard SQL.
        _ => format!("'{}'", value.replace('\'', "''")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_cannot_end_the_name_or_value_early() {
        assert_eq!(quote_identifier(r#"a"b"#), r#""a""b""#);
        assert_eq!(quote_literal("O'Brien"), "'O''Brien'");
        assert_eq!(quote_literal(r"\'; drop"), r"E'\\''; drop'");
    }
}
