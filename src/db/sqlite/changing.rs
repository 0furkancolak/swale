//! The connection that makes one approved change.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use anyhow::{Result, anyhow};
use rusqlite::{Connection, InterruptHandle, types::ValueRef};

use super::{
    STEPS_PER_CHECK, describe, open_to_change, quote_identifier, read_cell,
    rows::{SqliteSql, refuse_bytes_as_text},
    took_too_long,
};
use crate::{
    db::{
        Row, Table,
        edit::{Applied, Change, Dialect, SqlSession},
    },
    settings::time_limit,
    undo::Proof,
};

type InterruptChange = Arc<Mutex<Option<InterruptHandle>>>;

/// The file is open for writing only while this exists.
pub struct Changing {
    connection: Arc<Mutex<Connection>>,
    /// What `cancel` stops.
    interrupt_change: InterruptChange,
}

impl Changing {
    pub async fn open(path: PathBuf, interrupt_change: InterruptChange) -> Result<Self> {
        let connection = tokio::task::spawn_blocking(move || open_to_change(&path));
        let connection = Arc::new(Mutex::new(connection.await??));
        Ok(Self { connection, interrupt_change })
    }

    /// Runs one statement, and ends it when it takes longer than the person allows.
    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let connection = self.connection.clone();
        let work = move || {
            let mut connection = connection.lock().unwrap_or_else(PoisonError::into_inner);
            let started = Instant::now();
            let is_late = move || started.elapsed() > time_limit();
            connection.progress_handler(STEPS_PER_CHECK, Some(is_late)).map_err(describe)?;
            work(&connection).map_err(|error| if is_late() { took_too_long() } else { error })
        };
        tokio::task::spawn_blocking(work).await?
    }

    async fn batch(&self, statement: &'static str) -> Result<()> {
        self.with(move |connection| connection.execute_batch(statement).map_err(describe)).await
    }
}

impl SqlSession for Changing {
    fn dialect(&self) -> &impl Dialect {
        &SqliteSql
    }

    /// Locks the file at once, so nobody changes a row between reading and writing it.
    async fn begin(&mut self) -> Result<()> {
        let interrupt = self.connection.lock().unwrap_or_else(PoisonError::into_inner).get_interrupt_handle();
        // Not for reading, so a look at what can be undone does not take the place of a change that runs. A handle
        // whose connection is closed does nothing.
        *self.interrupt_change.lock().unwrap_or_else(PoisonError::into_inner) = Some(interrupt);
        self.batch("BEGIN IMMEDIATE").await
    }

    async fn begin_reading(&mut self) -> Result<()> {
        self.batch("PRAGMA query_only = ON; BEGIN").await
    }

    /// A commit that fails leaves the transaction open, and closing the connection then takes it back.
    async fn commit(&mut self, _: &Proof<'_>) -> Result<()> {
        self.batch("COMMIT").await
    }

    async fn rollback(&mut self) -> Result<()> {
        self.batch("ROLLBACK; PRAGMA query_only = OFF").await
    }

    async fn rows(&mut self, statement: &str) -> Result<Vec<Row>> {
        let statement = statement.to_owned();
        self.with(move |connection| read_rows(connection, &statement)).await
    }

    async fn execute(&mut self, statement: &str) -> Result<u64> {
        let statement = statement.to_owned();
        self.with(move |connection| {
            connection.execute(&statement, []).map(|count| count as u64).map_err(describe)
        })
        .await
    }

    async fn apply(&mut self, table: &Table, change: &Change, statement: &str) -> Result<Applied> {
        if let Change::Update { row, cells } = change {
            let columns: Vec<_> = cells.iter().map(|cell| table.columns[cell.column].clone()).collect();
            let (table, key) = (table.clone(), row.key.clone());
            self.with(move |connection| {
                columns.iter().try_for_each(|column| refuse_bytes_as_text(connection, &table, &key, column))
            })
            .await?;
        }
        if matches!(change, Change::Delete { .. }) {
            return Ok(Applied { affected_rows: self.execute(statement).await?, key: None });
        }
        let key = table.key.iter().map(|column| quote_identifier(&column.name));
        let returning = format!("{statement} RETURNING {}", key.collect::<Vec<_>>().join(", "));
        let mut rows = self.rows(&returning).await?;
        let affected_rows = rows.len() as u64;
        Ok(Applied { affected_rows, key: rows.pop().and_then(|row| row.into_iter().collect()) })
    }
}

fn read_rows(connection: &Connection, statement: &str) -> Result<Vec<Row>> {
    let mut statement = connection.prepare(statement).map_err(describe)?;
    let mut found = statement.raw_query();
    let mut rows = Vec::new();
    while let Some(row) = found.next().map_err(describe)? {
        // The number from before the first row can be from before another program changed the table.
        let count = row.as_ref().column_count();
        let cells = (0..count).map(|index| match row.get_ref(index).map_err(describe)? {
            // Other bytes would come back as something else.
            ValueRef::Text(text) => {
                let text = std::str::from_utf8(text)
                    .map_err(|_| anyhow!(said!("A text here is not valid UTF-8")))?;
                Ok(Some(text.to_owned()))
            }
            value => Ok(read_cell(value)),
        });
        rows.push(cells.collect::<Result<_>>()?);
    }
    Ok(rows)
}
