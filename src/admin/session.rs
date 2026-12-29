//! A connection that may write, for approved work only. The one that reads stays as it is.

use anyhow::{Result, bail};
use mysql_async::{Conn, prelude::Queryable as _};
use tokio_postgres::{Client, SimpleQueryMessage};

use crate::db::{Row, Server, mysql, postgres};

/// Waiting for a lock also makes everyone wait who comes later, so a change gives up soon.
const POSTGRES_SETUP: &str = "SET default_transaction_read_only = off; SET lock_timeout = '10s'";
/// Without a strict mode MySQL cuts values that do not fit and only warns about it.
const MYSQL_SETUP: [&str; 2] = [
    "SET SESSION sql_mode = CONCAT(REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', ''), ',STRICT_ALL_TABLES')",
    "SET SESSION lock_wait_timeout = 10",
];

pub enum Session {
    Postgres(Client),
    MySql(Box<Conn>),
}

impl Session {
    pub async fn open(server: &Server) -> Result<Self> {
        match server {
            Server::Postgres(postgres) => {
                let client = postgres.open_session().await?;
                client.batch_execute(POSTGRES_SETUP).await.map_err(postgres::describe)?;
                Ok(Self::Postgres(client))
            }
            Server::MySql(mysql) => {
                let mut connection = mysql.open_session().await?;
                for statement in MYSQL_SETUP {
                    connection.query_drop(statement).await.map_err(mysql::describe)?;
                }
                Ok(Self::MySql(Box::new(connection)))
            }
            other => bail!(said!("Swale cannot administer %{engine} yet", engine = other.engine().label())),
        }
    }

    pub async fn execute(&mut self, statement: &str) -> Result<()> {
        match self {
            Self::Postgres(client) => client.batch_execute(statement).await.map_err(postgres::describe),
            Self::MySql(connection) => connection.query_drop(statement).await.map_err(mysql::describe),
        }
    }

    pub async fn rows(&mut self, statement: &str) -> Result<Vec<Row>> {
        match self {
            Self::Postgres(client) => {
                let messages = client.simple_query(statement).await.map_err(postgres::describe)?;
                let rows = messages.into_iter().filter_map(|message| match message {
                    SimpleQueryMessage::Row(row) => {
                        Some((0..row.len()).map(|index| row.get(index).map(str::to_owned)).collect())
                    }
                    _ => None,
                });
                Ok(rows.collect())
            }
            Self::MySql(connection) => {
                let rows: Vec<mysql_async::Row> =
                    connection.query(statement).await.map_err(mysql::describe)?;
                Ok(rows.into_iter().map(mysql::read_row).collect())
            }
        }
    }

    pub async fn begin(&mut self) -> Result<()> {
        match self {
            Self::Postgres(_) => self.execute("BEGIN READ WRITE").await,
            Self::MySql(_) => self.execute("START TRANSACTION READ WRITE").await,
        }
    }

    pub async fn commit(&mut self) -> Result<()> {
        self.execute("COMMIT").await
    }

    pub async fn rollback(&mut self) -> Result<()> {
        self.execute("ROLLBACK").await
    }
}
