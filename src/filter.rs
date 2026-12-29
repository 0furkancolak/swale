//! Filters that are picked instead of typed: a column, an operator and a value. They become a condition in the
//! language of the engine, next to what the person typed.

pub mod case;
pub mod suggest;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{
    Column, Engine,
    sql::{name_for, value_for},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Operator {
    #[default]
    Is,
    IsNot,
    Contains,
    ContainsNot,
    StartsWith,
    EndsWith,
    More,
    AtLeast,
    Less,
    AtMost,
    /// The values are separated by commas.
    OneOf,
    IsNull,
    IsNotNull,
}

impl Operator {
    pub const ALL: [Self; 13] = [
        Self::Is,
        Self::IsNot,
        Self::Contains,
        Self::ContainsNot,
        Self::StartsWith,
        Self::EndsWith,
        Self::More,
        Self::AtLeast,
        Self::Less,
        Self::AtMost,
        Self::OneOf,
        Self::IsNull,
        Self::IsNotNull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Is => phrase!("is"),
            Self::IsNot => phrase!("is not"),
            Self::Contains => phrase!("contains"),
            Self::ContainsNot => phrase!("does not contain"),
            Self::StartsWith => phrase!("starts with"),
            Self::EndsWith => phrase!("ends with"),
            Self::More => phrase!("is more than"),
            Self::AtLeast => phrase!("is at least"),
            Self::Less => phrase!("is less than"),
            Self::AtMost => phrase!("is at most"),
            Self::OneOf => phrase!("is one of"),
            Self::IsNull => phrase!("is NULL"),
            Self::IsNotNull => phrase!("is not NULL"),
        }
    }

    /// With a whole value, which can be chosen instead of typed.
    pub fn compares(self) -> bool {
        matches!(self, Self::Is | Self::IsNot | Self::More | Self::AtLeast | Self::Less | Self::AtMost)
    }

    pub fn takes_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Condition {
    pub column: String,
    pub operator: Operator,
    pub value: String,
}

/// What a table is filtered by. A row has to pass all of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    /// In the engine's own language.
    pub typed: String,
    pub conditions: Vec<Condition>,
}

/// Redis filters by the name of a key and Qdrant by its own JSON, which are typed.
pub fn can_filter_by_column(engine: Engine) -> bool {
    engine.speaks_sql() || engine == Engine::MongoDb
}

impl Filters {
    /// The filter to send, empty for every row.
    pub fn text(&self, engine: Engine, columns: &[Column]) -> Result<String> {
        if self.conditions.is_empty() {
            return Ok(self.typed.clone());
        }
        let column_of = |condition: &Condition| {
            let column = columns.iter().find(|column| column.name == condition.column);
            column.with_context(|| said!("There is no column %{column}", column = condition.column))
        };
        if engine == Engine::MongoDb {
            let mut parts = Vec::new();
            if !self.typed.trim().is_empty() {
                let typed: Value = serde_json::from_str(&self.typed).with_context(|| {
                    tr!(
                        "The filter is not a JSON object like %{filter_example}",
                        filter_example = engine.filter_example()
                    )
                })?;
                parts.push(typed);
            }
            for condition in &self.conditions {
                parts.push(json!({ &condition.column: mongodb_test(column_of(condition)?, condition) }));
            }
            return Ok(json!({ "$and": parts }).to_string());
        }
        if !engine.speaks_sql() {
            bail!(said!("%{engine} rows are filtered by typing", engine = engine.label()));
        }
        let mut parts = Vec::new();
        if !self.typed.trim().is_empty() {
            // The line break ends a comment before it reaches the parenthesis.
            parts.push(format!("({}\n)", self.typed));
        }
        for condition in &self.conditions {
            parts.push(sql_test(engine, column_of(condition)?, condition));
        }
        Ok(parts.join(" AND "))
    }
}

fn sql_test(engine: Engine, column: &Column, condition: &Condition) -> String {
    let name = name_for(engine, &column.name);
    let value = &condition.value;
    // SQLite compares by the type of the column, and one without a type tells 7 from '7'.
    let is_number = engine == Engine::Sqlite && column.data_type.is_empty() && value.parse::<f64>().is_ok();
    let literal = if is_number { value.clone() } else { value_for(engine, value) };
    match condition.operator {
        Operator::Is => format!("{name} = {literal}"),
        Operator::IsNot => format!("{name} <> {literal}"),
        Operator::More => format!("{name} > {literal}"),
        Operator::AtLeast => format!("{name} >= {literal}"),
        Operator::Less => format!("{name} < {literal}"),
        Operator::AtMost => format!("{name} <= {literal}"),
        Operator::Contains => like(engine, &name, "%", value, "%"),
        Operator::ContainsNot => format!("NOT ({})", like(engine, &name, "%", value, "%")),
        Operator::StartsWith => like(engine, &name, "", value, "%"),
        Operator::EndsWith => like(engine, &name, "%", value, ""),
        Operator::OneOf => {
            let values = value.split(',').map(|value| value_for(engine, value.trim()));
            format!("{name} IN ({})", values.collect::<Vec<_>>().join(", "))
        }
        Operator::IsNull => format!("{name} IS NULL"),
        Operator::IsNotNull => format!("{name} IS NOT NULL"),
    }
}

/// Compares as text, so it also finds a part of a number or a date.
fn like(engine: Engine, name: &str, before: &str, value: &str, after: &str) -> String {
    // ClickHouse always reads a backslash as the sign that the next character means itself.
    let escape = if engine == Engine::ClickHouse { '\\' } else { '!' };
    let mut pattern = String::from(before);
    for character in value.chars() {
        // SQL Server also reads `[abc]` as one of these letters.
        if character == escape || matches!(character, '%' | '_' | '[') {
            pattern.push(escape);
        }
        pattern.push(character);
    }
    pattern += after;
    let pattern = value_for(engine, &pattern);
    match engine {
        Engine::Postgres => format!("{name}::text ILIKE {pattern} ESCAPE '!'"),
        Engine::ClickHouse => format!("toString({name}) ILIKE {pattern}"),
        Engine::MySql => format!("CAST({name} AS CHAR) LIKE {pattern} ESCAPE '!'"),
        Engine::SqlServer => format!("CONVERT(nvarchar(max), {name}) LIKE {pattern} ESCAPE '!'"),
        _ => format!("CAST({name} AS TEXT) LIKE {pattern} ESCAPE '!'"),
    }
}

fn mongodb_test(column: &Column, condition: &Condition) -> Value {
    let value = condition.value.as_str();
    let pattern = |before: &str, after: &str| {
        let mut pattern = String::from(before);
        for character in value.chars() {
            if character.is_ascii_punctuation() {
                pattern.push('\\');
            }
            pattern.push(character);
        }
        json!({ "$regex": pattern + after, "$options": "i" })
    };
    match condition.operator {
        Operator::Is => json!({ "$in": mongodb_values(column, value) }),
        Operator::IsNot => json!({ "$nin": mongodb_values(column, value) }),
        Operator::More => json!({ "$gt": mongodb_value(column, value) }),
        Operator::AtLeast => json!({ "$gte": mongodb_value(column, value) }),
        Operator::Less => json!({ "$lt": mongodb_value(column, value) }),
        Operator::AtMost => json!({ "$lte": mongodb_value(column, value) }),
        Operator::Contains => pattern("", ""),
        Operator::ContainsNot => json!({ "$not": pattern("", "") }),
        Operator::StartsWith => pattern("^", ""),
        Operator::EndsWith => pattern("", "$"),
        Operator::OneOf => {
            let values: Vec<Value> =
                value.split(',').flat_map(|value| mongodb_values(column, value.trim())).collect();
            json!({ "$in": values })
        }
        Operator::IsNull => json!({ "$eq": null }),
        Operator::IsNotNull => json!({ "$ne": null }),
    }
}

/// The value as the column has it, and as text, because a field can hold both.
fn mongodb_values(column: &Column, value: &str) -> Vec<Value> {
    let mut values = vec![mongodb_value(column, value), Value::from(value)];
    values.dedup();
    values
}

/// Falls back to text when the value does not fit the type.
fn mongodb_value(column: &Column, value: &str) -> Value {
    let has_type = |name: &str| column.data_type.split(" | ").any(|known| known == name);
    let number = || value.parse::<serde_json::Number>().ok().map(Value::Number);
    let typed = if has_type("decimal") && value.parse::<f64>().is_ok() {
        Some(json!({ "$numberDecimal": value }))
    } else if column.is_numeric || ["int", "long", "double"].into_iter().any(has_type) {
        number()
    } else if has_type("objectId") && value.parse::<bson::oid::ObjectId>().is_ok() {
        Some(json!({ "$oid": value }))
    } else if has_type("date") && bson::DateTime::parse_rfc3339_str(value).is_ok() {
        Some(json!({ "$date": value }))
    } else if has_type("bool") {
        value.parse::<bool>().ok().map(Value::Bool)
    } else {
        None
    };
    typed.unwrap_or_else(|| Value::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRICKY: &str = r"50%_[a]\' OR 1=1 --!";

    fn columns() -> Vec<Column> {
        let column = |name: &str, data_type: &str, is_numeric| Column {
            name: name.into(),
            data_type: data_type.into(),
            is_numeric,
        };
        vec![column("na\"me`]", "text", false), column("age", "int", true), column("any", "", false)]
    }

    fn condition(column: usize, operator: Operator, value: &str) -> Condition {
        Condition { column: columns()[column].name.clone(), operator, value: value.into() }
    }

    #[test]
    fn every_condition_only_reads_and_stays_one_condition() {
        for engine in [
            Engine::Postgres,
            Engine::MySql,
            Engine::ClickHouse,
            Engine::Sqlite,
            Engine::SqlServer,
            Engine::MongoDb,
        ] {
            for operator in Operator::ALL {
                let filters =
                    Filters { typed: String::new(), conditions: vec![condition(0, operator, TRICKY)] };
                let text = filters.text(engine, &columns()).unwrap();
                crate::guard::refuse_writes_in_filter(engine, &text)
                    .unwrap_or_else(|error| panic!("{engine:?} {text}: {error}"));
            }
        }
    }

    #[test]
    fn typed_and_picked_filters_hold_together() {
        let conditions = vec![condition(1, Operator::AtLeast, "18"), condition(2, Operator::Is, "7")];
        let mut filters = Filters { typed: "a = 1 OR b = 2 -- why".into(), conditions };
        assert_eq!(
            filters.text(Engine::Sqlite, &columns()).unwrap(),
            "(a = 1 OR b = 2 -- why\n) AND \"age\" >= '18' AND \"any\" = 7"
        );
        filters.typed = r#"{"a": 1}"#.into();
        assert_eq!(
            filters.text(Engine::MongoDb, &columns()).unwrap(),
            r#"{"$and":[{"a":1},{"age":{"$gte":18}},{"any":{"$in":["7"]}}]}"#
        );
        filters.conditions = vec![condition(1, Operator::Is, "1")];
        filters.conditions[0].column = "gone".into();
        assert!(filters.text(Engine::Sqlite, &columns()).is_err());
    }

    #[test]
    fn sqlite_finds_what_the_person_wrote() {
        let file = rusqlite::Connection::open_in_memory().unwrap();
        file.execute_batch("CREATE TABLE people (\"na\"\"me`]\" TEXT, age INTEGER, any)").unwrap();
        for (name, age) in [(Some(TRICKY), 41), (Some("50 of them"), 5), (None, 141)] {
            file.execute("INSERT INTO people VALUES (?1, ?2, ?2)", (name, age)).unwrap();
        }
        let ages = |conditions: Vec<Condition>| {
            let filter =
                Filters { typed: String::new(), conditions }.text(Engine::Sqlite, &columns()).unwrap();
            let mut statement =
                file.prepare(&format!("SELECT age FROM people WHERE {filter} ORDER BY age")).unwrap();
            let ages = statement.query_map([], |row| row.get(0)).unwrap();
            ages.collect::<rusqlite::Result<Vec<i64>>>().unwrap()
        };
        assert_eq!(ages(vec![condition(0, Operator::Is, TRICKY)]), [41]);
        assert_eq!(ages(vec![condition(0, Operator::StartsWith, "50%_[")]), [41]);
        assert_eq!(ages(vec![condition(0, Operator::Contains, "OF")]), [5]);
        assert_eq!(ages(vec![condition(0, Operator::IsNull, "")]), [141]);
        assert_eq!(ages(vec![condition(1, Operator::Contains, "41")]), [41, 141]);
        assert_eq!(ages(vec![condition(1, Operator::More, "9"), condition(2, Operator::Less, "100")]), [41]);
        assert_eq!(ages(vec![condition(1, Operator::OneOf, "5, 141")]), [5, 141]);
    }
}
