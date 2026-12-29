//! ClickHouse forgets a connection's owner between two queries, so only running queries can be listed.

use std::collections::HashMap;

use anyhow::Result;

use super::{Activity, Figure, MAX_SESSIONS, Session, Values};
use crate::db::Server;

pub(super) const COUNTERS: &str = "
    SELECT metric, value FROM system.metrics
    WHERE metric IN ('Query', 'TCPConnection', 'HTTPConnection', 'MySQLConnection', 'PostgreSQLConnection')";

pub(super) const QUERIES: &str = "
    SELECT query_id, user, current_database,
           if(client_name != '', client_name, http_user_agent) AS application,
           toString(address) AS client,
           if(is_cancelled, 'stopping', 'running') AS state,
           toUInt64(elapsed) AS seconds,
           substringUTF8(query, 1, 500) AS query
    FROM system.processes
    WHERE query_id != queryID()
    ORDER BY elapsed DESC
    LIMIT 200";

pub async fn read(server: &Server) -> Result<Activity> {
    let counters = server.run(COUNTERS, MAX_SESSIONS).await?;
    let counters: HashMap<String, u64> = Values::of(&counters)
        .filter_map(|values| Some((values.text("metric"), values.number("value").ok()?)))
        .collect();
    let counter = |name: &str| counters.get(name).copied().unwrap_or(0);
    let mut figures = vec![
        // One of them is this question.
        Figure::new(tr!("Running queries"), counter("Query").saturating_sub(1)),
        Figure::new(tr!("Native connections"), counter("TCPConnection")),
        Figure::new(tr!("HTTP connections"), counter("HTTPConnection")),
    ];
    // Few servers use these, so they show only when there is something to see.
    let rare = [
        (tr!("MySQL connections"), "MySQLConnection"),
        (tr!("PostgreSQL connections"), "PostgreSQLConnection"),
    ];
    let rare = rare.map(|(label, metric)| (label, counter(metric)));
    figures.extend(
        rare.into_iter().filter(|(_, count)| *count > 0).map(|(label, count)| Figure::new(label, count)),
    );

    let queries = server.run(QUERIES, MAX_SESSIONS).await?;
    let sessions = Values::of(&queries).map(|values| Session {
        id: values.text("query_id"),
        user: values.text("user"),
        database: values.text("current_database"),
        application: values.text("application"),
        client: values.text("client"),
        state: values.text("state"),
        duration: values.seconds("seconds"),
        query: values.text("query"),
        ..Session::default()
    });
    Ok(Activity { figures, sessions: Some(sessions.collect()), ..Activity::default() })
}

/// None for an identifier with characters that would need quoting. Clients choose it themselves.
pub fn statement_to_cancel(query_id: &str) -> Option<String> {
    let is_plain = |character: char| character.is_ascii_alphanumeric() || "-_.:".contains(character);
    let is_safe = !query_id.is_empty() && query_id.chars().all(is_plain);
    is_safe.then(|| format!("KILL QUERY WHERE query_id = '{query_id}'"))
}
