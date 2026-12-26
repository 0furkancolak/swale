//! Statements with values beside them. The server puts them together, so a value is never read as SQL.

use anyhow::Result;
use mysql_async::{Params, Value, prelude::Queryable as _};

use super::{MySql, read_cell, result_column};
use crate::db::{QueryResult, Row};

impl MySql {
    /// `statement` has a question mark in the place of each value.
    pub async fn run_bound(
        &self,
        statement: &str,
        values: &[Option<String>],
        max_rows: usize,
    ) -> Result<QueryResult> {
        let values = values.iter().map(|value| match value {
            Some(text) => Value::Bytes(text.clone().into_bytes()),
            None => Value::NULL,
        });
        let mut connection = self.connection.lock().await;
        let mut answer = connection
            .exec_iter(statement, Params::Positional(values.collect()))
            .await
            .map_err(|error| self.failed(error))?;
        let columns = answer.columns().unwrap_or_default();
        let mut result =
            QueryResult { columns: columns.iter().map(result_column).collect(), ..QueryResult::default() };
        while let Some(row) = answer.next().await.map_err(|error| self.failed(error))? {
            if result.rows.len() == max_rows {
                result.is_cut = true;
                // Stopping the statement makes the rest short, which the protocol sends in any case.
                let _ = self.cancel().await;
                break;
            }
            result.rows.push(read_bound_row(row));
        }
        if let Err(error) = answer.drop_result().await
            && !result.is_cut
        {
            return Err(self.failed(error));
        }
        Ok(result)
    }
}

fn read_bound_row(row: mysql_async::Row) -> Row {
    let columns = row.columns();
    let cells = columns.iter().zip(row.unwrap_raw()).map(|(column, value)| match value? {
        Value::Time(is_negative, days, hours, minutes, seconds, micros) => {
            let sign = if is_negative { "-" } else { "" };
            let hours = days * 24 + u32::from(hours);
            let fraction = if micros == 0 { String::new() } else { format!(".{micros:06}") };
            Some(format!("{sign}{hours:02}:{minutes:02}:{seconds:02}{fraction}"))
        }
        // Written as a literal, with quotes around it.
        date @ Value::Date(..) => Some(date.as_sql(false).trim_matches('\'').to_owned()),
        other => read_cell(column, other),
    });
    cells.collect()
}
