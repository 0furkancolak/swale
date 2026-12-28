//! What a column holds, whatever the engine calls it. Found in the values of a file or in the type of a column,
//! and turned into a type of the target.

use crate::db::Engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Boolean,
    /// Up to 64 bits.
    Integer,
    Decimal {
        /// Digits before and after the point.
        whole: usize,
        fraction: usize,
    },
    Float,
    Date,
    Time,
    Timestamp,
    /// With an offset from UTC.
    TimestampWithZone,
    Uuid,
    Json,
    Bytes,
    Text {
        /// None when nobody counted them.
        longest: Option<usize>,
    },
}

/// Watches the values of one column of a file and keeps the narrowest kind that fits all of them.
#[derive(Clone, Debug, Default)]
pub struct Detector {
    seen: Option<Kind>,
    longest: usize,
    whole: usize,
    fraction: usize,
    pub has_null: bool,
}

impl Detector {
    pub fn see(&mut self, value: Option<&str>) {
        let Some(value) = value else {
            self.has_null = true;
            return;
        };
        self.longest = self.longest.max(value.chars().count());
        // Nothing is wider than text, so the rest of the column only needs counting.
        if matches!(self.seen, Some(Kind::Text { .. })) {
            return;
        }
        let kind = kind_of_value(value);
        if let Kind::Integer | Kind::Decimal { .. } = kind {
            let digits = value.trim_start_matches('-');
            let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
            self.whole = self.whole.max(whole.len());
            self.fraction = self.fraction.max(fraction.len());
        }
        self.seen = Some(match self.seen {
            None => kind,
            Some(seen) => common(seen, kind),
        });
    }

    pub fn kind(&self) -> Kind {
        match self.seen {
            Some(Kind::Decimal { .. }) => Kind::Decimal { whole: self.whole, fraction: self.fraction },
            None | Some(Kind::Text { .. }) => Kind::Text { longest: Some(self.longest) },
            Some(kind) => kind,
        }
    }
}

const TEXT: Kind = Kind::Text { longest: None };
const DECIMAL: Kind = Kind::Decimal { whole: 0, fraction: 0 };

fn common(one: Kind, other: Kind) -> Kind {
    let is_exact = |kind| matches!(kind, Kind::Integer | Kind::Decimal { .. });
    let is_number = |kind| is_exact(kind) || kind == Kind::Float;
    match (one, other) {
        _ if one == other => one,
        _ if is_exact(one) && is_exact(other) => DECIMAL,
        _ if is_number(one) && is_number(other) => Kind::Float,
        _ => TEXT,
    }
}

fn kind_of_value(value: &str) -> Kind {
    let bytes = value.as_bytes();
    match bytes.first() {
        None => return TEXT,
        Some(b'{' | b'[') if serde_json::from_str::<serde::de::IgnoredAny>(value).is_ok() => {
            return Kind::Json;
        }
        Some(b't' | b'T' | b'f' | b'F')
            if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") =>
        {
            return Kind::Boolean;
        }
        _ => {}
    }
    if let Some(number) = kind_of_number(value) {
        return number;
    }
    if is_uuid(bytes) {
        return Kind::Uuid;
    }
    kind_of_time(bytes).unwrap_or(TEXT)
}

/// None for a number that would not come back as it was, such as `007` or `+90`.
fn kind_of_number(value: &str) -> Option<Kind> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if !digits.starts_with(|first: char| first.is_ascii_digit()) {
        return None;
    }
    let has_leading_zero = digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.");
    if has_leading_zero {
        return None;
    }
    if digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(if value.parse::<i64>().is_ok() { Kind::Integer } else { DECIMAL });
    }
    let (whole, fraction) = digits.split_once('.')?;
    let is_decimal =
        !fraction.is_empty() && (whole.bytes().chain(fraction.bytes())).all(|byte| byte.is_ascii_digit());
    if is_decimal {
        return Some(DECIMAL);
    }
    let is_exponent = value.contains(['e', 'E']) && value.parse::<f64>().is_ok_and(f64::is_finite);
    is_exponent.then_some(Kind::Float)
}

pub fn is_uuid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Only the ISO 8601 order, because `01/02/2026` means two different days.
fn kind_of_time(bytes: &[u8]) -> Option<Kind> {
    let number = |from: usize, length: usize| -> Option<u32> {
        std::str::from_utf8(bytes.get(from..from + length)?).ok()?.parse().ok()
    };
    let is_at = |index: usize, expected: &[u8]| bytes.get(index).is_some_and(|byte| expected.contains(byte));
    let is_date = number(0, 4).is_some()
        && is_at(4, b"-")
        && number(5, 2).is_some_and(|month| (1..=12).contains(&month))
        && is_at(7, b"-")
        && number(8, 2).is_some_and(|day| (1..=31).contains(&day));
    if !is_date {
        return None;
    }
    if bytes.len() == 10 {
        return Some(Kind::Date);
    }
    let is_time = is_at(10, b" T")
        && number(11, 2).is_some_and(|hour| hour < 24)
        && is_at(13, b":")
        && number(14, 2).is_some_and(|minute| minute < 60);
    if !is_time {
        return None;
    }
    let mut rest = &bytes[16..];
    if rest.first() == Some(&b':') {
        let is_second = rest.get(1..3).is_some_and(|second| second.iter().all(u8::is_ascii_digit));
        if !is_second {
            return None;
        }
        rest = &rest[3..];
        if rest.first() == Some(&b'.') {
            let digits = rest[1..].iter().take_while(|byte| byte.is_ascii_digit()).count();
            rest = &rest[1 + digits..];
        }
    }
    match rest {
        [] => Some(Kind::Timestamp),
        [b'Z' | b'z'] => Some(Kind::TimestampWithZone),
        [b'+' | b'-', offset @ ..]
            if matches!(offset.len(), 2 | 4 | 5)
                && offset.iter().all(|byte| byte.is_ascii_digit() || *byte == b':') =>
        {
            Some(Kind::TimestampWithZone)
        }
        _ => None,
    }
}

/// What a column of this type holds. Text for everything that has no counterpart in other engines.
pub fn of_type(engine: Engine, data_type: &str) -> Kind {
    let lowercase = data_type.to_ascii_lowercase();
    // ClickHouse wraps the types of columns that may be NULL.
    let inner = lowercase.trim_start_matches("nullable(").trim_start_matches("lowcardinality(");
    let name = inner.split(['(', ' ', ')']).next().unwrap_or_default();
    let sizes: Vec<usize> = inner
        .split_once('(')
        .and_then(|(_, rest)| rest.split(')').next())
        .map(|sizes| sizes.split(',').filter_map(|size| size.trim().parse().ok()).collect())
        .unwrap_or_default();
    match name {
        _ if lowercase.ends_with("[]") => TEXT,
        "boolean" | "bool" => Kind::Boolean,
        // The way MySQL spells a boolean.
        "tinyint" if engine == Engine::MySql && sizes == [1] => Kind::Boolean,
        "bigint" if lowercase.contains("unsigned") => Kind::Decimal { whole: 20, fraction: 0 },
        "uint64" => Kind::Decimal { whole: 20, fraction: 0 },
        "smallint" | "integer" | "int" | "bigint" | "tinyint" | "mediumint" | "year" | "int8" | "int16"
        | "int32" | "int64" | "uint8" | "uint16" | "uint32" => Kind::Integer,
        "numeric" | "decimal" => match sizes.as_slice() {
            [precision, scale] => Kind::Decimal { whole: precision.saturating_sub(*scale), fraction: *scale },
            [precision] => Kind::Decimal { whole: *precision, fraction: 0 },
            _ => Kind::Decimal { whole: 35, fraction: 30 },
        },
        "real" | "double" | "float" | "float32" | "float64" => Kind::Float,
        "date" | "date32" => Kind::Date,
        "time" if !lowercase.contains("with time zone") => Kind::Time,
        "timestamp" if engine == Engine::Postgres && lowercase.contains("with time zone") => {
            Kind::TimestampWithZone
        }
        // MySQL keeps it in UTC and shows it in the zone of the session, which is UTC while copying.
        "timestamp" if engine == Engine::MySql => Kind::TimestampWithZone,
        "timestamp" | "datetime" | "datetime64" => Kind::Timestamp,
        "uuid" => Kind::Uuid,
        "json" | "jsonb" => Kind::Json,
        "bytea" | "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" => Kind::Bytes,
        "character" | "varchar" | "char" => Kind::Text { longest: sizes.first().copied() },
        _ => TEXT,
    }
}

/// The type a new table gets for this kind.
pub fn type_name(engine: Engine, kind: Kind) -> String {
    let is_mysql = engine == Engine::MySql;
    match kind {
        Kind::Boolean => "boolean".into(),
        Kind::Integer => "bigint".into(),
        Kind::Decimal { whole, fraction } if is_mysql => {
            // MySQL rounds what does not fit without a word, so what is beyond its limits stays text.
            let precision = (whole + fraction).max(1);
            if precision > 65 || fraction > 30 {
                "longtext".into()
            } else {
                format!("decimal({precision},{fraction})")
            }
        }
        Kind::Decimal { .. } => "numeric".into(),
        Kind::Float if is_mysql => "double".into(),
        Kind::Float => "double precision".into(),
        Kind::Date => "date".into(),
        Kind::Time if is_mysql => "time(6)".into(),
        Kind::Time => "time".into(),
        Kind::Timestamp | Kind::TimestampWithZone if is_mysql => "datetime(6)".into(),
        Kind::Timestamp => "timestamp".into(),
        Kind::TimestampWithZone => "timestamptz".into(),
        Kind::Uuid if is_mysql => "char(36)".into(),
        Kind::Uuid => "uuid".into(),
        Kind::Json if is_mysql => "json".into(),
        Kind::Json => "jsonb".into(),
        Kind::Bytes if is_mysql => "longblob".into(),
        Kind::Bytes => "bytea".into(),
        Kind::Text { longest: Some(longest) } if is_mysql && longest <= 255 => "varchar(255)".into(),
        Kind::Text { .. } if is_mysql => "longtext".into(),
        Kind::Text { .. } => "text".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(values: &[&str]) -> Kind {
        let mut detector = Detector::default();
        values.iter().for_each(|value| detector.see(Some(value)));
        detector.kind()
    }

    #[test]
    fn a_column_gets_the_narrowest_kind_that_keeps_its_values() {
        assert_eq!(detect(&["1", "-20"]), Kind::Integer);
        assert_eq!(detect(&["1", "99999999999999999999"]), Kind::Decimal { whole: 20, fraction: 0 });
        assert_eq!(detect(&["1", "-2.50"]), Kind::Decimal { whole: 1, fraction: 2 });
        assert_eq!(detect(&["1", "1.5e3"]), Kind::Float);
        assert_eq!(detect(&["007"]), Kind::Text { longest: Some(3) });
        assert_eq!(detect(&["+905321234567"]), Kind::Text { longest: Some(13) });
        assert_eq!(detect(&["1", "x"]), Kind::Text { longest: Some(1) });
        assert_eq!(detect(&["TRUE", "false"]), Kind::Boolean);
        assert_eq!(detect(&["2026-12-25"]), Kind::Date);
        assert_eq!(detect(&["01/02/2026"]), Kind::Text { longest: Some(10) });
        assert_eq!(detect(&["2026-12-25T10:00:00.123Z", "2026-12-25 10:00+03"]), Kind::TimestampWithZone);
        assert_eq!(detect(&["2026-12-25 10:00", "2026-12-25"]), Kind::Text { longest: Some(16) });
        assert_eq!(detect(&["{\"a\": 1}", "[]"]), Kind::Json);
        assert_eq!(detect(&["9f0c0000-0000-4000-8000-000000000001"]), Kind::Uuid);
        assert_eq!(detect(&[]), Kind::Text { longest: Some(0) });
    }

    #[test]
    fn types_find_their_counterpart() {
        let across = |from, name, to| type_name(to, of_type(from, name));
        assert_eq!(across(Engine::MySql, "tinyint(1)", Engine::Postgres), "boolean");
        assert_eq!(across(Engine::MySql, "bigint unsigned", Engine::Postgres), "numeric");
        assert_eq!(across(Engine::Postgres, "numeric(12,2)", Engine::MySql), "decimal(12,2)");
        assert_eq!(across(Engine::Postgres, "character varying(300)", Engine::MySql), "longtext");
        assert_eq!(across(Engine::Postgres, "timestamp with time zone", Engine::MySql), "datetime(6)");
        assert_eq!(across(Engine::Postgres, "integer[]", Engine::MySql), "longtext");
        assert_eq!(across(Engine::ClickHouse, "Nullable(UInt64)", Engine::Postgres), "numeric");
    }
}
