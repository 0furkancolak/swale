use std::collections::HashMap;

use anyhow::{Context as _, Result};

use super::{Activity, Figure, MAX_SESSIONS, Session, Values, hidden_sessions_note};
use crate::db::{QueryResult, Server};

pub(super) const COUNTERS: &str =
    "SHOW GLOBAL STATUS WHERE Variable_name IN ('Threads_connected', 'Threads_running')";

/// The list of sessions does not show who waits for a locked row.
pub(super) const ROW_LOCKS: &str = "SELECT waiting_pid, blocking_pid FROM sys.innodb_lock_waits LIMIT 200";

/// The server's own threads are not connections.
pub(super) const SESSIONS: &str = "
    SELECT ID, USER, HOST, DB, COMMAND, TIME, STATE, LEFT(INFO, 500) AS QUERY,
           @@max_connections AS MAX_CONNECTIONS, ID = CONNECTION_ID() AS IS_OWN
    FROM information_schema.PROCESSLIST
    WHERE USER NOT IN ('system user', 'event_scheduler')
    ORDER BY ID = CONNECTION_ID() DESC, COMMAND = 'Sleep', TIME DESC
    LIMIT 201";

pub async fn read(server: &Server) -> Result<Activity> {
    let result = server.run(SESSIONS, MAX_SESSIONS + 1).await?;
    let counters = server.run(COUNTERS, 2).await?;
    let counters: HashMap<String, u64> = Values::of(&counters)
        .filter_map(|values| Some((values.text("Variable_name"), values.number("Value").ok()?)))
        .collect();
    let counter =
        |name: &str| counters.get(name).copied().with_context(|| said!("The server left out %{name}", name));
    let connected = counter("Threads_connected")?;

    let own = Values::of(&result).next().context(said!("The server did not list this connection"))?;
    let max_connections = own.number("MAX_CONNECTIONS")?;
    let is_other = |values: &Values| values.optional("IS_OWN") == Some("0");
    let mut sessions: Vec<Session> =
        Values::of(&result).filter(is_other).map(|values| read_session(&values)).collect();

    let unlisted = connected.saturating_sub(result.rows.len() as u64);
    let mut notes = Vec::new();
    if sessions.len() == MAX_SESSIONS {
        notes.push(tr!("The %{most} busiest sessions are listed.", most = MAX_SESSIONS));
    } else if unlisted > 0 {
        notes.push(hidden_sessions_note(unlisted));
    }
    match server.run(ROW_LOCKS, MAX_SESSIONS).await {
        Ok(locks) => note_row_locks(&mut sessions, &locks),
        Err(_) => {
            notes.push(tr!("Who waits for a locked row is not shown, because this login may not see it."))
        }
    }
    Ok(Activity {
        figures: vec![
            Figure::used(tr!("Connections"), connected, max_connections),
            // One of them is this question.
            Figure::new(tr!("Running"), counter("Threads_running")?.saturating_sub(1)),
            Figure::unwanted(
                tr!("Waiting for a lock"),
                sessions.iter().filter(|session| session.is_waiting).count() as u64,
            ),
        ],
        sessions: Some(sessions),
        notes,
        ..Activity::default()
    })
}

fn note_row_locks(sessions: &mut [Session], locks: &QueryResult) {
    for lock in Values::of(locks) {
        let waiting = lock.text("waiting_pid");
        if let Some(session) = sessions.iter_mut().find(|session| session.id == waiting) {
            session.is_waiting = true;
            session.state = tr!("waiting for a lock");
            session.blocked_by.push(lock.text("blocking_pid"));
        }
    }
    // Stable, so the rest stays in the order of the server.
    sessions.sort_by_key(|session| !session.is_waiting);
}

fn read_session(values: &Values) -> Session {
    let command = values.text("COMMAND");
    let progress = values.text("STATE");
    let state = match command.as_str() {
        "Sleep" => "idle".into(),
        _ if progress.is_empty() => command.to_lowercase(),
        _ => progress.to_lowercase(),
    };
    Session {
        id: values.text("ID"),
        user: values.text("USER"),
        database: values.text("DB"),
        client: values.text("HOST"),
        // Such as "waiting for table metadata lock".
        is_waiting: state.starts_with("waiting for") && state.ends_with("lock"),
        state,
        duration: values.seconds("TIME"),
        query: values.text("QUERY"),
        ..Session::default()
    }
}
