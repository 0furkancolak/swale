//! Column types: the same one under its many names, and which changes keep every value.

use super::sql::Dialect;

/// `timestamp(3) with time zone` or `text[]`, taken apart.
#[derive(Debug, PartialEq, Eq)]
struct Parts {
    /// In lower case, with one space between words.
    base: String,
    arguments: Vec<String>,
    /// What follows the arguments, such as "unsigned".
    suffix: String,
    /// Such as "[]".
    array: String,
}

fn take_apart(data_type: &str) -> Parts {
    let data_type = data_type.trim();
    let without_array = data_type.trim_end_matches(|next: char| "[]0123456789".contains(next));
    // `int4` ends in a digit too, so only cut where the brackets start.
    let array_start = data_type[without_array.len()..].find('[').map(|at| without_array.len() + at);
    let (data_type, array) = data_type.split_at(array_start.unwrap_or(data_type.len()));
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let (base, arguments, suffix) = match (data_type.find('('), data_type.rfind(')')) {
        (Some(open), Some(close)) if open < close => {
            let arguments = split_arguments(&data_type[open + 1..close]);
            (words(&data_type[..open]), arguments, data_type[close + 1..].trim().to_owned())
        }
        _ => (words(data_type), Vec::new(), String::new()),
    };
    // "int unsigned" and "int(10) unsigned" are the same.
    for ending in ["unsigned", "without time zone", "with time zone"] {
        if let Some(start) = base.strip_suffix(ending)
            && !start.is_empty()
        {
            let base = start.trim_end().to_owned();
            return Parts { base, arguments, suffix: ending.to_owned(), array: array.to_owned() };
        }
    }
    Parts { base, arguments, suffix, array: array.to_owned() }
}

/// At commas outside quotes.
fn split_arguments(text: &str) -> Vec<String> {
    let mut arguments = vec![String::new()];
    let mut is_quoted = false;
    for next in text.chars() {
        if next == '\'' {
            is_quoted = !is_quoted;
        }
        if next == ',' && !is_quoted {
            arguments.push(String::new());
        } else {
            arguments.last_mut().expect("there is always one").push(next);
        }
    }
    arguments.into_iter().map(|argument| argument.trim().to_owned()).collect()
}

impl Parts {
    fn text(&self) -> String {
        let mut text = self.base.clone();
        if !self.arguments.is_empty() {
            text = format!("{text}({})", self.arguments.join(","));
        }
        if !self.suffix.is_empty() {
            text = format!("{text} {}", self.suffix);
        }
        text + &self.array
    }

    fn number(&self, position: usize) -> Option<u32> {
        self.arguments.get(position)?.parse().ok()
    }
}

/// The integer behind `serial` and its sisters, which count up by themselves.
pub fn counting_type(data_type: &str) -> Option<&'static str> {
    match data_type.to_lowercase().as_str() {
        "smallserial" | "serial2" => Some("smallint"),
        "serial" | "serial4" => Some("integer"),
        "bigserial" | "serial8" => Some("bigint"),
        _ => None,
    }
}

/// The type as this engine itself writes it, so that two spellings can be compared. A type of another engine
/// becomes the closest one here.
pub fn usual_type(data_type: &str, dialect: Dialect) -> String {
    let mut parts = take_apart(data_type);
    match dialect {
        Dialect::Postgres => to_postgres(&mut parts),
        Dialect::MySql | Dialect::MariaDb => to_mysql(&mut parts, dialect),
        // Any text is a type there.
        Dialect::Sqlite => {}
    }
    parts.text()
}

fn to_postgres(parts: &mut Parts) {
    let is_unsigned = parts.suffix.eq_ignore_ascii_case("unsigned");
    if is_unsigned {
        parts.suffix.clear();
    }
    let base = match parts.base.as_str() {
        "bigint" | "int8" if is_unsigned => {
            parts.arguments = vec!["20".into(), "0".into()];
            "numeric"
        }
        "int" | "integer" | "int4" | "mediumint" if is_unsigned => "bigint",
        "int" | "integer" | "int4" | "mediumint" => "integer",
        "int8" | "bigint" => "bigint",
        "int2" | "smallint" | "tinyint" => "smallint",
        "varchar" | "nvarchar" | "varchar2" | "character varying" => "character varying",
        "char" | "nchar" | "bpchar" | "character" => {
            if parts.arguments.is_empty() {
                parts.arguments.push("1".into());
            }
            "character"
        }
        "bool" | "boolean" => "boolean",
        "decimal" | "dec" | "numeric" => {
            if parts.arguments.len() == 1 {
                parts.arguments.push("0".into());
            }
            "numeric"
        }
        "float4" | "real" => "real",
        "float" | "float8" | "double" | "double precision" => {
            parts.arguments.clear();
            "double precision"
        }
        "datetime" | "timestamp" | "timestamptz" => {
            let has_zone = parts.base == "timestamptz" || parts.suffix == "with time zone";
            parts.suffix = if has_zone { "with time zone" } else { "without time zone" }.into();
            "timestamp"
        }
        "time" | "timetz" => {
            let has_zone = parts.base == "timetz" || parts.suffix == "with time zone";
            parts.suffix = if has_zone { "with time zone" } else { "without time zone" }.into();
            "time"
        }
        "blob" | "tinyblob" | "mediumblob" | "longblob" | "binary" | "varbinary" => {
            parts.arguments.clear();
            "bytea"
        }
        "tinytext" | "mediumtext" | "longtext" | "clob" | "string" => "text",
        _ => return,
    };
    let is_whole = matches!(base, "integer" | "bigint" | "smallint");
    if is_whole {
        // Only MySQL has a display width.
        parts.arguments.clear();
    }
    parts.base = base.to_owned();
}

fn to_mysql(parts: &mut Parts, dialect: Dialect) {
    if !parts.array.is_empty() {
        *parts = take_apart("json");
    }
    let has_zone = parts.suffix == "with time zone";
    if parts.suffix.ends_with("time zone") {
        let is_without_zone = !has_zone && parts.base == "timestamp";
        parts.suffix.clear();
        if is_without_zone {
            parts.base = "datetime".into();
        }
    }
    let with_length = |parts: &mut Parts, length: &str| {
        if parts.arguments.is_empty() {
            parts.arguments.push(length.into());
        }
    };
    let base = match parts.base.as_str() {
        "bool" | "boolean" => {
            parts.arguments = vec!["1".into()];
            "tinyint"
        }
        "tinyint" => {
            if parts.arguments != ["1"] {
                parts.arguments.clear();
            }
            "tinyint"
        }
        "int" | "integer" | "int4" => {
            parts.arguments.clear();
            "int"
        }
        "int8" | "bigint" => {
            parts.arguments.clear();
            "bigint"
        }
        "int2" | "smallint" => {
            parts.arguments.clear();
            "smallint"
        }
        "mediumint" => {
            parts.arguments.clear();
            "mediumint"
        }
        "year" => {
            parts.arguments.clear();
            "year"
        }
        "decimal" | "dec" | "numeric" => {
            with_length(parts, "10");
            if parts.arguments.len() == 1 {
                parts.arguments.push("0".into());
            }
            "decimal"
        }
        "varchar" | "nvarchar" | "varchar2" | "character varying" => {
            with_length(parts, "255");
            "varchar"
        }
        "char" | "character" | "nchar" | "bpchar" => {
            with_length(parts, "1");
            "char"
        }
        "bit" => {
            with_length(parts, "1");
            "bit"
        }
        "binary" => {
            with_length(parts, "1");
            "binary"
        }
        "varbinary" => {
            with_length(parts, "255");
            "varbinary"
        }
        "float4" => "float",
        "float8" | "double precision" | "real" => "double",
        "timestamptz" => "timestamp",
        "timetz" => "time",
        "uuid" if dialect == Dialect::MySql => {
            parts.arguments = vec!["36".into()];
            "char"
        }
        // MariaDB keeps JSON as text and says so.
        "json" | "jsonb" if dialect == Dialect::MariaDb => "longtext",
        "jsonb" => "json",
        "bytea" => "longblob",
        "citext" | "string" | "clob" => "text",
        "inet" | "cidr" => {
            parts.arguments = vec!["45".into()];
            "varchar"
        }
        "interval" => {
            parts.arguments = vec!["255".into()];
            "varchar"
        }
        _ => return,
    };
    parts.base = base.to_owned();
}

/// Whether every value of `from` fits `to` unchanged. Both as `usual_type` writes them. Unsure means no.
pub fn keeps_every_value(from: &str, to: &str) -> bool {
    let (from, to) = (take_apart(from), take_apart(to));
    if from.array != to.array {
        return false;
    }
    let is_unsigned = |parts: &Parts| parts.suffix.eq_ignore_ascii_case("unsigned");
    if let (Some(from_bytes), Some(to_bytes)) = (integer_bytes(&from.base), integer_bytes(&to.base)) {
        return match (is_unsigned(&from), is_unsigned(&to)) {
            (false, true) => false,
            (true, false) => from_bytes < to_bytes,
            _ => from_bytes <= to_bytes,
        };
    }
    if !from.suffix.eq_ignore_ascii_case(&to.suffix) {
        return false;
    }
    let is_decimal = |parts: &Parts| matches!(parts.base.as_str(), "numeric" | "decimal");
    if is_decimal(&to) {
        let Some((to_precision, to_scale)) = to.number(0).zip(to.number(1)) else {
            return is_decimal(&from) || integer_bytes(&from.base).is_some();
        };
        let to_whole = to_precision.saturating_sub(to_scale);
        if let Some(bytes) = integer_bytes(&from.base) {
            // Digits of the largest value.
            let digits = [0, 3, 5, 8, 10, 10, 10, 10, 20][bytes];
            return digits <= to_whole;
        }
        return is_decimal(&from)
            && from.number(0).zip(from.number(1)).is_some_and(|(precision, scale)| {
                scale <= to_scale && precision.saturating_sub(scale) <= to_whole
            });
    }
    if let (Some(from_length), Some(to_length)) = (text_length(&from), text_length(&to)) {
        return from_length <= to_length;
    }
    if from.base == "enum" && to.base == "enum" {
        return from.arguments.iter().all(|value| to.arguments.contains(value));
    }
    let more_digits = |from: &Parts, to: &Parts| from.number(0).unwrap_or(6) <= to.number(0).unwrap_or(6);
    match (from.base.as_str(), to.base.as_str()) {
        ("real", "double precision") | ("float", "double") => true,
        ("date", "timestamp" | "datetime") => true,
        ("timestamp", "timestamp") | ("time", "time") => more_digits(&from, &to),
        // MySQL has no fraction of a second unless asked for one.
        ("datetime", "datetime") => from.number(0).unwrap_or(0) <= to.number(0).unwrap_or(0),
        _ => false,
    }
}

fn integer_bytes(base: &str) -> Option<usize> {
    match base {
        "tinyint" => Some(1),
        "smallint" => Some(2),
        "mediumint" => Some(3),
        "int" | "integer" => Some(4),
        "bigint" => Some(8),
        _ => None,
    }
}

/// The most characters it surely holds. `char` pads and cuts blanks, so it is not one of these.
fn text_length(parts: &Parts) -> Option<u64> {
    match parts.base.as_str() {
        "character varying" | "varchar" => Some(parts.number(0).map_or(u64::MAX, u64::from)),
        // PostgreSQL and SQLite have no limit here. MySQL has 65,535 bytes, which a varchar never exceeds.
        "text" => Some(u64::MAX),
        "tinytext" => Some(63),
        "mediumtext" | "longtext" => Some(u64::MAX),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_type_has_one_spelling_per_engine() {
        let postgres = |data_type| usual_type(data_type, Dialect::Postgres);
        assert_eq!(postgres("INT"), "integer");
        assert_eq!(postgres("int4"), "integer");
        assert_eq!(postgres("varchar(80)"), "character varying(80)");
        assert_eq!(postgres("timestamptz(3)"), "timestamp(3) with time zone");
        assert_eq!(postgres("timestamp with time zone"), "timestamp with time zone");
        assert_eq!(postgres("datetime"), "timestamp without time zone");
        assert_eq!(postgres("decimal(10, 2)"), "numeric(10,2)");
        assert_eq!(postgres("bigint unsigned"), "numeric(20,0)");
        assert_eq!(postgres("int[]"), "integer[]");
        assert_eq!(postgres("vector(3)"), "vector(3)");
        let mysql = |data_type| usual_type(data_type, Dialect::MySql);
        assert_eq!(mysql("int(11) unsigned"), "int unsigned");
        assert_eq!(mysql("boolean"), "tinyint(1)");
        assert_eq!(mysql("varchar"), "varchar(255)");
        assert_eq!(mysql("timestamp without time zone"), "datetime");
        assert_eq!(mysql("timestamp with time zone"), "timestamp");
        assert_eq!(mysql("uuid"), "char(36)");
        assert_eq!(mysql("text[]"), "json");
        assert_eq!(mysql("enum('a,b','C')"), "enum('a,b','C')");
        assert_eq!(usual_type("json", Dialect::MariaDb), "longtext");
    }

    #[test]
    fn only_a_wider_type_keeps_every_value() {
        for (from, to) in [
            ("integer", "bigint"),
            ("int unsigned", "bigint"),
            ("integer", "numeric(10,0)"),
            ("integer", "numeric"),
            ("character varying(10)", "character varying(20)"),
            ("character varying(10)", "text"),
            ("numeric(10,2)", "numeric(12,3)"),
            ("enum('a')", "enum('a','b')"),
            ("date", "timestamp"),
        ] {
            assert!(keeps_every_value(from, to), "{from} to {to}");
            assert!(!keeps_every_value(to, from), "{to} to {from}");
        }
        for (from, to) in [
            ("bigint", "bigint unsigned"),
            ("numeric(10,2)", "numeric(10,3)"),
            ("text", "integer"),
            ("text", "text[]"),
            ("character(5)", "text"),
            ("timestamp without time zone", "timestamp with time zone"),
        ] {
            assert!(!keeps_every_value(from, to), "{from} to {to}");
        }
    }
}
