//! Filters that find nothing, or fail, only because of upper and lower case.

use std::time::Duration;

use anyhow::Result;

use super::{
    Condition, Filters, Operator,
    suggest::{Kind, KnownColumn, TextTest, text_tests, tokens},
};
use crate::db::{
    Column, Engine, Relation, Server,
    sql::{name_for, value_for},
};

/// The search for other spellings reads at most this many rows.
pub const MAX_SEARCHED_ROWS: usize = 100_000;
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SPELLINGS: usize = 5;

/// A column that the filter names in the wrong case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RightCase {
    /// As the engine writes it, with its quotes.
    pub name: String,
    /// The whole filter with the right name.
    pub typed: String,
}

/// Only for engines that tell `createdAt` from `createdat`. The others find the column as it is.
pub fn with_right_case(typed: &str, engine: Engine, columns: &[Column]) -> Option<RightCase> {
    if !matches!(engine, Engine::Postgres | Engine::ClickHouse) {
        return None;
    }
    let tokens = tokens(typed, engine)?;
    tokens.iter().enumerate().find_map(|(position, token)| {
        let is_function = tokens.get(position + 1).is_some_and(|next| next.is("("));
        if is_function || !matches!(token.kind, Kind::Word | Kind::Name) {
            return None;
        }
        // PostgreSQL reads a name without quotes in small letters.
        let read_as = match (engine, token.kind) {
            (Engine::Postgres, Kind::Word) => token.text.to_lowercase(),
            _ => token.name().to_owned(),
        };
        if columns.iter().any(|column| column.name == read_as) {
            return None;
        }
        let column = columns.iter().find(|column| column.name.to_lowercase() == read_as.to_lowercase())?;
        let name = name_for(engine, &column.name);
        let end = token.start + token.text.len();
        let typed = format!("{}{name}{}", &typed[..token.start], &typed[end..]);
        Some(RightCase { name, typed })
    })
}

/// What a filter without rows would find if it did not mind the case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtherCase {
    Found {
        /// As the person wrote it.
        value: String,
        /// The spellings in the table, the most frequent first.
        spellings: Vec<Spelling>,
        /// Finds all of them.
        any_case: Filters,
    },
    /// Nothing was found among the rows that were read, and there are more.
    TooLarge { value: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spelling {
    pub value: String,
    pub rows: u64,
    /// The filter with this value in place of the typed one. None for a pattern, which has no single spelling.
    pub filters: Option<Filters>,
}

struct Search {
    column: String,
    value: String,
    is_pattern: bool,
    any_case: Filters,
    /// The filter with another value in the same place.
    with_value: Box<dyn Fn(&str) -> Filters + Send>,
}

/// Reads once, a limited number of rows, for the first condition on text. None when case makes no difference.
pub async fn look_for_other_case(
    server: &Server,
    relation: &Relation,
    columns: &[Column],
    filters: &Filters,
) -> Result<Option<OtherCase>> {
    let engine = server.engine();
    let Some(search) = plan_search(filters, engine, columns) else { return Ok(None) };
    let column = name_for(engine, &search.column);
    let condition = search.any_case.text(engine, columns)?;
    let table = table_name(engine, relation);
    let searched = match engine {
        Engine::SqlServer => format!("SELECT TOP ({MAX_SEARCHED_ROWS}) * FROM {table}"),
        _ => format!("SELECT * FROM {table} LIMIT {MAX_SEARCHED_ROWS}"),
    };
    // The line break ends a comment in the filter before it reaches the parenthesis.
    let spellings = format!(
        "SELECT {column}, count(*) FROM ({searched}) AS t WHERE ({condition}\n) GROUP BY {column} ORDER BY 2 DESC"
    );
    let rows = read_quickly(server, &spellings, MAX_SPELLINGS).await?;
    let spelling = |row: &Vec<Option<String>>| {
        let value = row.first()?.clone()?;
        let rows = row.get(1)?.as_deref()?.parse().ok()?;
        let filters = (!search.is_pattern).then(|| (search.with_value)(&value));
        Some(Spelling { value, rows, filters })
    };
    let spellings: Vec<Spelling> = rows.iter().filter_map(spelling).collect();
    // The rows came in the meantime, or the value was not the reason.
    if spellings.iter().any(|spelling| spelling.value == search.value) {
        return Ok(None);
    }
    if !spellings.is_empty() {
        return Ok(Some(OtherCase::Found { value: search.value, spellings, any_case: search.any_case }));
    }
    let count = read_quickly(server, &format!("SELECT count(*) FROM ({searched}) AS t"), 1).await?;
    let count = count.first().and_then(|row| row.first()?.as_deref()?.parse::<usize>().ok());
    let is_cut = count.is_some_and(|count| count >= MAX_SEARCHED_ROWS);
    Ok(is_cut.then_some(OtherCase::TooLarge { value: search.value }))
}

async fn read_quickly(server: &Server, statement: &str, max_rows: usize) -> Result<Vec<Vec<Option<String>>>> {
    match tokio::time::timeout(SEARCH_TIMEOUT, server.run(statement, max_rows)).await {
        Ok(result) => Ok(result?.rows),
        Err(_) => {
            _ = server.cancel().await;
            // Nobody asked for this search, so its end is no error.
            Ok(Vec::new())
        }
    }
}

fn plan_search(filters: &Filters, engine: Engine, columns: &[Column]) -> Option<Search> {
    if !engine.speaks_sql() {
        return None;
    }
    let known: Vec<KnownColumn> = columns
        .iter()
        .map(|column| KnownColumn {
            name: column.name.clone(),
            data_type: column.data_type.clone(),
            is_numeric: column.is_numeric,
            ..KnownColumn::default()
        })
        .collect();
    let typed = text_tests(&filters.typed, engine, &known).into_iter().find(|test| has_letters(&test.value));
    if let Some(test) = typed {
        let TextTest { column, value, range, value_range, is_pattern } = test;
        let same_place = move |filters: &Filters, range: &std::ops::Range<usize>, text: &str| {
            let typed = &filters.typed;
            let typed = format!("{}{text}{}", &typed[..range.start], &typed[range.end..]);
            Filters { typed, ..filters.clone() }
        };
        let any_case = same_place(filters, &range, &without_case(engine, &column, &value, is_pattern));
        let before = filters.clone();
        let with_value =
            Box::new(move |other: &str| same_place(&before, &value_range, &value_for(engine, other)));
        return Some(Search { column, value, is_pattern, any_case, with_value });
    }
    let is_text_test = |condition: &Condition| {
        let column = known.iter().find(|column| column.name == condition.column);
        condition.operator == Operator::Is
            && has_letters(&condition.value)
            && column.is_some_and(KnownColumn::holds_text)
    };
    let position = filters.conditions.iter().position(is_text_test)?;
    let Condition { column, value, .. } = filters.conditions[position].clone();
    let mut any_case = filters.clone();
    any_case.conditions.remove(position);
    let test = without_case(engine, &column, &value, false);
    any_case.typed = match any_case.typed.trim() {
        "" => test,
        typed => format!("({typed}\n) AND {test}"),
    };
    let before = filters.clone();
    let with_value = Box::new(move |other: &str| {
        let mut filters = before.clone();
        filters.conditions[position].value = other.to_owned();
        filters
    });
    Some(Search { column, value, is_pattern: false, any_case, with_value })
}

fn has_letters(value: &str) -> bool {
    value.to_lowercase() != value.to_uppercase()
}

fn without_case(engine: Engine, column: &str, value: &str, is_pattern: bool) -> String {
    let (name, value) = (name_for(engine, column), value_for(engine, value));
    match (is_pattern, engine) {
        (true, Engine::Postgres | Engine::ClickHouse) => format!("{name} ILIKE {value}"),
        (true, _) => format!("lower({name}) LIKE lower({value})"),
        (false, _) => format!("lower({name}) = lower({value})"),
    }
}

fn table_name(engine: Engine, relation: &Relation) -> String {
    let name = name_for(engine, &relation.name);
    if relation.schema.is_empty() { name } else { format!("{}.{name}", name_for(engine, &relation.schema)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> Vec<Column> {
        let column = |name: &str| Column { name: name.into(), data_type: "text".into(), is_numeric: false };
        vec![column("createdAt"), column("status"), column("Status2")]
    }

    fn typed(text: &str) -> Filters {
        Filters { typed: text.into(), conditions: Vec::new() }
    }

    #[test]
    fn a_name_in_the_wrong_case_gets_its_quotes() {
        let fix = |text, engine| with_right_case(text, engine, &columns()).map(|right| right.typed);
        let filter = "status = 'createdat' and createdAt > '2026'";
        let right = "status = 'createdat' and \"createdAt\" > '2026'";
        assert_eq!(fix(filter, Engine::Postgres).as_deref(), Some(right));
        assert_eq!(fix("\"Status\" = 'a'", Engine::Postgres).as_deref(), Some("\"status\" = 'a'"));
        assert_eq!(fix("STATUS = 'a'", Engine::Postgres), None, "PostgreSQL finds it");
        assert_eq!(fix("STATUS = 'a'", Engine::ClickHouse).as_deref(), Some("`status` = 'a'"));
        assert_eq!(fix("createdat = 'a'", Engine::MySql), None);
        assert_eq!(fix("gone = 'a'", Engine::Postgres), None);
    }

    #[test]
    fn a_text_is_looked_for_in_any_case() {
        let filters = typed("status2 <> 'x' and status = 'it''s paid' -- why");
        let search = plan_search(&filters, Engine::Sqlite, &columns()).unwrap();
        assert_eq!(search.value, "it's paid");
        assert_eq!(
            search.any_case.typed,
            "status2 <> 'x' and lower(\"status\") = lower('it''s paid') -- why"
        );
        assert_eq!((search.with_value)("It's Paid").typed, "status2 <> 'x' and status = 'It''s Paid' -- why");

        let search = plan_search(&typed("status like 'p%'"), Engine::Postgres, &columns()).unwrap();
        assert_eq!((search.is_pattern, search.any_case.typed.as_str()), (true, "\"status\" ILIKE 'p%'"));
        for filter in
            ["status = '7'", "status <> 'paid'", "not status = 'paid'", "lower(status) = 'paid'", ""]
        {
            assert!(plan_search(&typed(filter), Engine::Sqlite, &columns()).is_none(), "{filter}");
        }
    }

    #[test]
    fn a_picked_condition_keeps_its_place() {
        let condition = Condition { column: "status".into(), operator: Operator::Is, value: "paid".into() };
        let filters = Filters { typed: "1 = 1".into(), conditions: vec![condition] };
        let search = plan_search(&filters, Engine::Sqlite, &columns()).unwrap();
        assert_eq!(search.any_case.typed, "(1 = 1\n) AND lower(\"status\") = lower('paid')");
        assert!(search.any_case.conditions.is_empty());
        assert_eq!((search.with_value)("Paid").conditions[0].value, "Paid");
    }
}
