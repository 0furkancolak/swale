//! Statements with values beside them, which SQLite puts in place without reading them as SQL.

use std::{sync::PoisonError, time::Instant};

use anyhow::{Result, anyhow};

use super::{STEPS_PER_CHECK, Sqlite, describe, read_statement};
use crate::{db::QueryResult, settings::time_limit};

impl Sqlite {
    /// `statement` has a question mark in the place of each value.
    pub async fn run_bound(
        &self,
        statement: &str,
        values: &[Option<String>],
        max_rows: usize,
    ) -> Result<QueryResult> {
        let connection = self.connection.clone();
        let (statement, values) = (statement.to_owned(), values.to_vec());
        tokio::task::spawn_blocking(move || {
            let mut connection = connection.lock().unwrap_or_else(PoisonError::into_inner);
            let started = Instant::now();
            let is_late = move || started.elapsed() > time_limit();
            connection.progress_handler(STEPS_PER_CHECK, Some(is_late)).map_err(describe)?;
            let run = || {
                let mut prepared = connection.prepare(&statement)?;
                for (index, value) in values.iter().enumerate() {
                    prepared.raw_bind_parameter(index + 1, value)?;
                }
                read_statement(&mut prepared, max_rows)
            };
            run().map_err(|error| {
                if is_late() {
                    anyhow!(said!(
                        "The statement took longer than %{seconds} seconds",
                        seconds = time_limit().as_secs()
                    ))
                } else {
                    describe(error)
                }
            })
        })
        .await?
    }
}
