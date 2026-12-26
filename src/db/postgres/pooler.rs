//! PgBouncer in front of a server. It describes itself in a database of its own, which answers SHOW commands and no
//! SQL.

use anyhow::Result;
use tokio_postgres::{Client, error::SqlState};

use super::{Postgres, describe, read_answer};
use crate::db::QueryResult;

pub(super) const DATABASE: &str = "pgbouncer";

/// What a login finds behind a connection.
pub enum PoolerConsole {
    /// The connection goes straight to PostgreSQL, or through a pooler without a console.
    Missing,
    /// There is one, and this login may not read it.
    Refused,
    Open(Console),
}

/// A connection that can only be asked what PgBouncer knows about itself.
pub struct Console(Client);

/// What the console answered to SHOW and these names.
pub struct ConsoleAnswers {
    pub databases: QueryResult,
    pub pools: QueryResult,
    pub statistics: QueryResult,
}

impl Console {
    pub async fn ask(&self) -> Result<ConsoleAnswers> {
        ask(&self.0).await
    }
}

impl Postgres {
    /// Tries the same address and login.
    pub async fn pooler_console(&self) -> PoolerConsole {
        let mut config = self.config.clone();
        config.dbname(DATABASE);
        match config.connect(self.tls.clone()).await {
            Ok((client, connection)) => {
                tokio::spawn(connection);
                if is_console(&client).await {
                    PoolerConsole::Open(Console(client))
                } else {
                    PoolerConsole::Missing
                }
            }
            Err(error) if error.code() == Some(&SqlState::PROTOCOL_VIOLATION) => PoolerConsole::Refused,
            Err(_) => PoolerConsole::Missing,
        }
    }

    /// Whether the person connected to PgBouncer's own database, which has no tables.
    pub fn is_pooler_console(&self) -> bool {
        self.is_pooler_console
    }

    /// For a connection that is the console itself.
    pub async fn ask_pooler(&self) -> Result<ConsoleAnswers> {
        ask(&self.client).await
    }
}

/// PostgreSQL has no setting called "version", so it refuses the question.
pub(super) async fn is_console(client: &Client) -> bool {
    client.simple_query("SHOW VERSION").await.is_ok()
}

async fn ask(client: &Client) -> Result<ConsoleAnswers> {
    Ok(ConsoleAnswers {
        databases: show(client, "SHOW DATABASES").await?,
        pools: show(client, "SHOW POOLS").await?,
        statistics: show(client, "SHOW STATS").await?,
    })
}

async fn show(client: &Client, command: &str) -> Result<QueryResult> {
    let answer = client.simple_query(command).await.map_err(describe)?;
    Ok(read_answer(answer, command, usize::MAX).result)
}
