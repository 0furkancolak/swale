//! What a server is doing right now: its connections, the queries they run, and the pool in front of it.
//!
//! Every engine has a file with a `read` function. MongoDB gets one too, and a line in `is_available` and in
//! `Monitor::read`.

mod clickhouse;
mod mysql;
mod pgbouncer;
mod postgres;
mod redis;

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, Result, anyhow, bail, ensure};

use crate::{
    db::{Engine, QueryResult, Server, postgres::pooler::PoolerConsole},
    guard::Approval,
};

/// The busiest come first, so the rest are idle ones.
const MAX_SESSIONS: usize = 200;

#[derive(Debug, Default)]
pub struct Activity {
    pub figures: Vec<Figure>,
    /// None without a pooler that can be read.
    pub pooler: Option<PoolerActivity>,
    /// None where only the pool can be seen.
    pub sessions: Option<Vec<Session>>,
    /// What is missing here, and why.
    pub notes: Vec<String>,
}

#[derive(Debug)]
pub struct PoolerActivity {
    pub figures: Vec<Figure>,
    /// Those with waiting clients come first.
    pub pools: Vec<Pool>,
}

/// One number of the overview.
#[derive(Debug, PartialEq, Eq)]
pub struct Figure {
    pub label: String,
    pub value: String,
    pub is_alarming: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub id: String,
    pub user: String,
    pub database: String,
    pub application: String,
    pub client: String,
    pub state: String,
    /// It cannot go on until another session lets it.
    pub is_waiting: bool,
    /// The sessions that hold the lock.
    pub blocked_by: Vec<String>,
    /// How long it has been in this state.
    pub duration: Option<Duration>,
    /// What it runs, or ran last. Only the start of a long one.
    pub query: String,
    /// When the session and its query began, which tells them apart from what took their place.
    started: String,
    query_started: String,
}

impl Session {
    pub fn is_idle(&self) -> bool {
        self.state.starts_with("idle")
    }

    fn is_same_session(&self, other: &Self) -> bool {
        self.id == other.id && self.started == other.started
    }

    fn runs_same_query(&self, other: &Self) -> bool {
        !other.is_idle() && self.query_started == other.query_started && self.query == other.query
    }
}

/// The connections that a pooler keeps for one user of one database.
#[derive(Debug, PartialEq, Eq)]
pub struct Pool {
    pub database: String,
    pub user: String,
    pub mode: String,
    pub active_clients: u64,
    pub waiting_clients: u64,
    pub longest_wait: Duration,
    pub active_servers: u64,
    pub idle_servers: u64,
    pub max_servers: Option<u64>,
}

/// What a person can stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The session stays connected.
    Query,
    /// Undoes its open transaction too.
    Session,
}

pub struct Monitor {
    server: Arc<Server>,
    pooler: PoolerConsole,
}

/// The others have no sessions, or no file here yet.
pub fn is_available(engine: Engine) -> bool {
    matches!(engine, Engine::Postgres | Engine::MySql | Engine::ClickHouse | Engine::Redis)
}

impl Monitor {
    /// Finds out once whether a pooler is in between. Its connection closes with the monitor.
    pub async fn start(server: Arc<Server>) -> Self {
        let pooler = match &*server {
            Server::Postgres(postgres) if !postgres.is_pooler_console() => postgres.pooler_console().await,
            _ => PoolerConsole::Missing,
        };
        Self { server, pooler }
    }

    /// shortcut: this waits behind a query of our own on the same connection, upgrade to a second connection when
    /// people watch their own long queries here.
    pub async fn read(&self) -> Result<Activity> {
        match &*self.server {
            Server::Postgres(console) if console.is_pooler_console() => {
                let pooler = pgbouncer::read(&console.ask_pooler().await?)?;
                Ok(Activity { pooler: Some(pooler), ..Activity::default() })
            }
            Server::Postgres(_) => {
                let mut activity = postgres::read(&self.server).await?;
                match &self.pooler {
                    PoolerConsole::Open(console) => {
                        activity.pooler = Some(pgbouncer::read(&console.ask().await?)?);
                    }
                    PoolerConsole::Refused => activity.notes.push(tr!(
                        "This connection goes through PgBouncer, but this login may not read its pools. \
                         PgBouncer allows it to users in stats_users."
                    )),
                    PoolerConsole::Missing => {}
                }
                Ok(activity)
            }
            Server::MySql(_) => mysql::read(&self.server).await,
            Server::ClickHouse(_) => clickhouse::read(&self.server).await,
            Server::Redis(server) => redis::read(server).await,
            _ => bail!(said!("%{engine} has no sessions to show", engine = self.server.engine().label())),
        }
    }

    /// What would stop it, or None when that is not possible here. It names nothing but a number or an identifier,
    /// so the list of changes never holds the text of a query.
    pub fn statement(&self, ending: Ending, session: &Session) -> Option<String> {
        let number = || session.id.parse::<u64>().ok();
        match (self.server.engine(), ending) {
            (Engine::Postgres, Ending::Query) => Some(format!("SELECT pg_cancel_backend({})", number()?)),
            (Engine::Postgres, Ending::Session) => {
                Some(format!("SELECT pg_terminate_backend({})", number()?))
            }
            (Engine::MySql, Ending::Query) => Some(format!("KILL QUERY {}", number()?)),
            (Engine::MySql, Ending::Session) => Some(format!("KILL {}", number()?)),
            (Engine::ClickHouse, Ending::Query) => clickhouse::statement_to_cancel(&session.id),
            _ => None,
        }
    }

    /// Sends what was approved, which is the `statement` for this session.
    ///
    /// shortcut: a session that starts another query within the last few milliseconds loses that one, upgrade when
    /// a server can name a single query.
    pub async fn end(&self, ending: Ending, session: &Session, approval: Approval) -> Result<()> {
        let is_gone = || match ending {
            Ending::Query => anyhow!(said!("That query had already finished")),
            Ending::Session => anyhow!(said!("That session had already ended")),
        };
        // A number can belong to a newer session by now.
        let activity = self.read().await?;
        let mut sessions = activity.sessions.iter().flatten();
        let current = sessions.find(|current| session.is_same_session(current)).ok_or_else(is_gone)?;
        ensure!(ending == Ending::Session || session.runs_same_query(current), is_gone());

        let changed = self.server.run_and_change(approval, 1).await?;
        // PostgreSQL answers false when it found nobody.
        let answer = changed.result.rows.first().and_then(|row| row.first()?.as_deref());
        ensure!(answer != Some("f"), is_gone());
        Ok(())
    }
}

impl Figure {
    fn new(label: String, value: impl ToString) -> Self {
        Self { label, value: value.to_string(), is_alarming: false }
    }

    /// Something that should be zero.
    fn unwanted(label: String, count: u64) -> Self {
        Self { is_alarming: count > 0, ..Self::new(label, count) }
    }

    /// Stands out when little is left.
    fn used(label: String, used: u64, limit: u64) -> Self {
        Self {
            is_alarming: used * 10 >= limit * 9,
            ..Self::new(label, tr!("%{used} of %{allowed}", used, allowed = limit))
        }
    }
}

fn hidden_sessions_note(count: u64) -> String {
    counted!(
        count,
        "%{count} more session is not listed, because this login may not see what others do.",
        "%{count} more sessions are not listed, because this login may not see what others do.",
        count
    )
}

/// Reads the values of one row by the names of their columns, which stay the same when a version adds some.
struct Values<'a> {
    result: &'a QueryResult,
    row: usize,
}

impl Values<'_> {
    fn of(result: &QueryResult) -> impl Iterator<Item = Values<'_>> {
        (0..result.rows.len()).map(move |row| Values { result, row })
    }

    fn optional(&self, column: &str) -> Option<&str> {
        let index = self.result.columns.iter().position(|known| known.name.eq_ignore_ascii_case(column))?;
        self.result.rows[self.row].get(index)?.as_deref()
    }

    /// Empty for NULL.
    fn text(&self, column: &str) -> String {
        self.optional(column).unwrap_or_default().to_owned()
    }

    fn number(&self, column: &str) -> Result<u64> {
        let value = self.optional(column).with_context(|| said!("The server left out %{column}", column))?;
        value.parse().with_context(|| said!("The server sent %{value} for %{column}", value, column))
    }

    /// None for NULL, and for the negative times some servers report.
    fn seconds(&self, column: &str) -> Option<Duration> {
        self.optional(column)?.parse().ok().map(Duration::from_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guard::{Class, classify};

    #[test]
    fn the_guard_lets_every_question_through() {
        let questions = [
            (Engine::Postgres, postgres::SESSIONS),
            (Engine::MySql, mysql::COUNTERS),
            (Engine::MySql, mysql::SESSIONS),
            (Engine::MySql, mysql::ROW_LOCKS),
            (Engine::ClickHouse, clickhouse::COUNTERS),
            (Engine::ClickHouse, clickhouse::QUERIES),
        ];
        for (engine, question) in questions {
            assert_eq!(classify(engine, question), Class::Reads, "{question}");
        }
    }

    #[test]
    fn a_query_id_cannot_carry_a_statement() {
        let statement = clickhouse::statement_to_cancel("8f14-a_1").unwrap();
        assert_eq!(statement, "KILL QUERY WHERE query_id = '8f14-a_1'");
        assert_eq!(classify(Engine::ClickHouse, &statement), Class::Changes);
        assert!(clickhouse::statement_to_cancel("x' OR '1'='1").is_none());
        assert!(clickhouse::statement_to_cancel("").is_none());
    }
}
