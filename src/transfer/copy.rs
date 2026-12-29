//! Rows of a table or a query as a source, read in one stream while they are written somewhere else.

use anyhow::{Context as _, Result, bail};
use futures_util::{TryStreamExt as _, pin_mut};
use mysql_async::prelude::Queryable as _;
use tokio::sync::mpsc;
use tokio_postgres::SimpleQueryMessage;

use super::{Batch, Record, file::Progress, kind, load::TargetColumn};
use crate::{
    admin::{names, session::Session},
    db::{Engine, Position, Relation, RelationKind, Row, Selection, Server, ValueLength, mysql, postgres},
    guard,
};

/// What is copied.
#[derive(Clone, Debug)]
pub enum Source {
    Table {
        schema: String,
        name: String,
    },
    /// One reading statement.
    Query(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceColumn {
    pub name: String,
    pub data_type: String,
}

impl Source {
    fn statement(&self, engine: Engine) -> String {
        match self {
            Self::Table { schema, name } => {
                format!("SELECT * FROM {}", names::qualified(engine, schema, name))
            }
            Self::Query(text) => text.trim().trim_end_matches(';').to_owned(),
        }
    }

    /// The columns with the types the server gives them. Reads no rows.
    pub async fn columns(&self, server: &Server) -> Result<Vec<SourceColumn>> {
        let engine = server.engine();
        if let Self::Query(text) = self {
            guard::refuse_writes(engine, text)?;
        }
        if let Self::Table { schema, name } = self {
            let table = server.open_table(relation(server, schema, name).await?).await?;
            let columns = table.columns.into_iter();
            return Ok(columns
                .map(|one| SourceColumn { name: one.name, data_type: one.data_type })
                .collect());
        }
        let mut session = open_reading(server).await?;
        let columns = match &mut session {
            Session::Postgres(client) => {
                let prepared = client.prepare(&self.statement(engine)).await.map_err(postgres::describe)?;
                let columns = prepared.columns().iter();
                columns
                    .map(|one| SourceColumn {
                        name: one.name().to_owned(),
                        data_type: one.type_().name().to_owned(),
                    })
                    .collect()
            }
            Session::MySql(connection) => {
                let prepared = connection.prep(self.statement(engine)).await.map_err(mysql::describe)?;
                let columns = prepared.columns().iter();
                columns
                    .map(|one| SourceColumn {
                        name: one.name_str().into_owned(),
                        data_type: mysql::type_of_result(one).to_owned(),
                    })
                    .collect()
            }
        };
        Ok(columns)
    }

    /// Sends every row in the order of the columns.
    pub async fn read(&self, server: &Server, progress: &Progress, output: &mpsc::Sender<Result<Batch>>) {
        let last = match self.read_all(server, progress, output).await {
            Ok(batch) => Ok(batch),
            Err(error) => Err(error),
        };
        // Closed when writing ended early, and then nobody needs the rest.
        _ = output.send(last).await;
    }

    async fn read_all(
        &self,
        server: &Server,
        progress: &Progress,
        output: &mpsc::Sender<Result<Batch>>,
    ) -> Result<Batch> {
        let engine = server.engine();
        if let Self::Query(text) = self {
            guard::refuse_writes(engine, text)?;
        }
        let mut rows = Rows { batch: Batch::default(), sent: 0, progress, output };
        if !matches!(engine, Engine::Postgres | Engine::MySql) {
            self.read_pages(server, &mut rows).await?;
            return Ok(rows.batch);
        }
        let statement = self.statement(engine);
        match open_reading(server).await? {
            Session::Postgres(client) => {
                let messages = client.simple_query_raw(&statement).await.map_err(postgres::describe)?;
                pin_mut!(messages);
                while let Some(message) = messages.try_next().await.map_err(postgres::describe)? {
                    if let SimpleQueryMessage::Row(row) = message {
                        let values = (0..row.len()).map(|index| row.get(index).map(str::to_owned)).collect();
                        rows.push(values).await?;
                    }
                }
            }
            Session::MySql(mut connection) => {
                let mut answer = connection.query_iter(statement).await.map_err(mysql::describe)?;
                while let Some(row) = answer.next().await.map_err(mysql::describe)? {
                    rows.push(mysql::read_row(row)).await?;
                }
            }
        }
        Ok(rows.batch)
    }

    /// For engines that only know pages.
    async fn read_pages(&self, server: &Server, rows: &mut Rows<'_>) -> Result<()> {
        let Self::Table { schema, name } = self else {
            bail!(said!(
                "Only whole tables can be copied out of %{engine}",
                engine = server.engine().label()
            ));
        };
        let table = server.open_table(relation(server, schema, name).await?).await?;
        let selection = Selection { value_length: ValueLength::Whole, ..Selection::default() };
        let mut position = Some(Position::Start);
        while let Some(current) = position {
            let page = server.page(&table, &selection, &current).await?;
            for row in page.rows {
                rows.push(row).await?;
            }
            position = page.next;
        }
        Ok(())
    }
}

struct Rows<'a> {
    batch: Batch,
    sent: u64,
    progress: &'a Progress,
    output: &'a mpsc::Sender<Result<Batch>>,
}

impl Rows<'_> {
    async fn push(&mut self, values: Row) -> Result<()> {
        self.sent += 1;
        self.batch.push(Record { line: self.sent, values });
        if self.batch.is_full() {
            if self.progress.is_stopped() {
                bail!(said!("Stopped"));
            }
            self.output
                .send(Ok(std::mem::take(&mut self.batch)))
                .await
                .ok()
                .context(said!("Writing ended early"))?;
        }
        Ok(())
    }
}

/// Everything read here is from one moment, and nothing can be changed by it.
async fn open_reading(server: &Server) -> Result<Session> {
    let mut session = Session::open(server).await?;
    match server.engine() {
        Engine::Postgres => {
            // The spelling that every other engine reads.
            let setup = "SET bytea_output = 'hex'; SET datestyle = 'ISO'; SET timezone = 'UTC';
                         SET extra_float_digits = 1; BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";
            session.execute(setup).await?;
        }
        _ => {
            session.execute("SET SESSION time_zone = '+00:00'").await?;
            session.execute("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY").await?;
        }
    }
    Ok(session)
}

async fn relation(server: &Server, schema: &str, name: &str) -> Result<Relation> {
    let relations = server.relations().await?;
    let found = relations
        .into_iter()
        .find(|one| one.schema == schema && one.name == name && one.kind != RelationKind::Keys);
    found.with_context(|| said!("%{name} no longer exists", name))
}

/// The columns of a new table for these. Between the same engines the types stay as they are.
pub fn target_columns(from: Engine, to: Engine, columns: &[SourceColumn]) -> Vec<TargetColumn> {
    let columns = columns.iter().map(|column| {
        let data_type = if from == to {
            column.data_type.clone()
        } else {
            kind::type_name(to, kind::of_type(from, &column.data_type))
        };
        TargetColumn { name: column.name.clone(), data_type }
    });
    columns.collect()
}
