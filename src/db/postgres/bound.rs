//! Statements with values beside them. The server puts them together, so a value is never read as SQL.

use std::pin::pin;

use anyhow::{Result, bail};
use futures_util::TryStreamExt as _;
use tokio_postgres::{
    Client, Column as ServerColumn,
    types::{Format, IsNull, ToSql, Type, private::BytesMut},
};

use super::{Postgres, describe, open, reading};
use crate::db::{Column, Engine, QueryResult, script};

/// A value as the person typed it. The server reads it as whatever type belongs in its place.
#[derive(Debug)]
struct Typed<'a>(Option<&'a str>);

impl ToSql for Typed<'_> {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        let Some(value) = self.0 else { return Ok(IsNull::Yes) };
        out.extend_from_slice(value.as_bytes());
        Ok(IsNull::No)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    fn to_sql_checked(
        &self,
        data_type: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        self.to_sql(data_type, out)
    }
}

impl Postgres {
    /// `statement` has `$1` and so on in the place of the values. It gets a connection of its own, because it takes
    /// several messages, and only a transaction around all of them keeps them from writing.
    pub async fn run_bound(
        &self,
        statement: &str,
        values: &[Option<String>],
        max_rows: usize,
    ) -> Result<QueryResult> {
        if script::lifts_protection(statement, Engine::Postgres) {
            bail!(said!("This would switch off the protection against changes"));
        }
        let client = open(&self.config, &self.tls).await.map_err(describe)?;
        client.batch_execute(&format!("BEGIN READ ONLY; {}", reading())).await.map_err(describe)?;
        self.set_changing(Some(client.cancel_token()));
        let result = read_bound(&client, statement, values, max_rows).await;
        self.set_changing(None);
        result
    }
}

async fn read_bound(
    client: &Client,
    statement: &str,
    values: &[Option<String>],
    max_rows: usize,
) -> Result<QueryResult> {
    let prepared = client.prepare(statement).await.map_err(describe)?;
    let columns = prepared.columns();
    let result_columns = columns.iter().map(|column| Column {
        name: column.name().to_owned(),
        data_type: String::new(),
        is_numeric: false,
    });
    let mut result = QueryResult { columns: result_columns.collect(), ..QueryResult::default() };
    let as_text = if columns.iter().all(is_text) {
        prepared
    } else {
        let as_text = as_text_statement(statement, columns, max_rows);
        client.prepare_typed(&as_text, prepared.params()).await.map_err(describe)?
    };
    let values: Vec<Typed> = values.iter().map(|value| Typed(value.as_deref())).collect();
    let rows = client.query_raw(&as_text, &values).await.map_err(describe)?;
    let mut rows = pin!(rows);
    while let Some(row) = rows.try_next().await.map_err(describe)? {
        if result.rows.len() == max_rows {
            result.is_cut = true;
            break;
        }
        let cells = (0..row.len()).map(|index| row.try_get::<_, Option<String>>(index).map_err(describe));
        result.rows.push(cells.collect::<Result<_>>()?);
    }
    Ok(result)
}

fn is_text(column: &ServerColumn) -> bool {
    [Type::TEXT, Type::VARCHAR, Type::NAME, Type::BPCHAR].contains(column.type_())
}

/// This way of asking returns numbers and dates in the server's own bytes, so the server writes them out first.
fn as_text_statement(statement: &str, columns: &[ServerColumn], max_rows: usize) -> String {
    // Two columns may have the same name.
    let names: Vec<String> = (0..columns.len()).map(|index| format!("c{index}")).collect();
    let texts: Vec<String> = names.iter().map(|name| format!("{name}::text")).collect();
    let (names, texts) = (names.join(", "), texts.join(", "));
    let first_word = statement.split_whitespace().next().unwrap_or_default();
    let changes_rows =
        ["insert", "update", "delete", "merge"].iter().any(|word| first_word.eq_ignore_ascii_case(word));
    // The line break ends a comment at the end of the statement.
    if changes_rows {
        format!("WITH answer({names}) AS ({statement}\n) SELECT {texts} FROM answer")
    } else {
        // One row more shows that there were more.
        format!("SELECT {texts} FROM ({statement}\n) AS answer({names}) LIMIT {}", max_rows.saturating_add(1))
    }
}
