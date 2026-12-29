use std::{cmp::Reverse, collections::HashMap, time::Duration};

use anyhow::{Context as _, Result};

use super::{Activity, Figure, MAX_SESSIONS, Session};
use crate::db::redis::Redis;

/// The server answers nobody else while it writes the list.
const MAX_LISTED_CLIENTS: u64 = 2_000;

pub async fn read(server: &Redis) -> Result<Activity> {
    let info = server.ask_text(&["INFO", "clients"]).await?;
    let counters: HashMap<&str, u64> = info
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter_map(|(name, value)| Some((name, value.trim().parse().ok()?)))
        .collect();
    let connected =
        *counters.get("connected_clients").context(said!("The server did not count its clients"))?;
    // Old servers leave the limit out.
    let connections = match counters.get("maxclients") {
        Some(limit) => Figure::used(tr!("Connections"), connected, *limit),
        None => Figure::new(tr!("Connections"), connected),
    };
    // Waiting for work is what BLPOP is for, so this is no alarm.
    let blocked = Figure::new(tr!("Blocked"), counters.get("blocked_clients").copied().unwrap_or(0));
    let mut activity = Activity { figures: vec![connections, blocked], ..Activity::default() };

    if connected > MAX_LISTED_CLIENTS {
        activity.notes.push(tr!("There are too many clients to list them without slowing the server down."));
        return Ok(activity);
    }
    match server.ask_text(&["CLIENT", "LIST"]).await {
        Ok(list) => {
            let mut sessions = read_clients(&list);
            if sessions.len() > MAX_SESSIONS {
                activity.notes.push(tr!(
                    "The %{most} busiest of %{count} clients are listed.",
                    most = MAX_SESSIONS,
                    count = sessions.len()
                ));
                sessions.truncate(MAX_SESSIONS);
            }
            activity.sessions = Some(sessions);
        }
        Err(error) => activity
            .notes
            .push(tr!("The clients could not be listed: %{error}", error = format!("{error:#}"))),
    }
    Ok(activity)
}

/// Blocked clients first, then those that did something last.
fn read_clients(list: &str) -> Vec<Session> {
    let mut sessions: Vec<Session> = list.lines().filter_map(read_client).collect();
    sessions.sort_by_key(|session| (Reverse(session.state == "blocked"), session.duration));
    sessions
}

/// None for this connection, which is the one that asks for the list.
fn read_client(line: &str) -> Option<Session> {
    let fields: HashMap<&str, &str> = line.split(' ').filter_map(|field| field.split_once('=')).collect();
    let field = |name: &str| fields.get(name).copied().unwrap_or_default();
    let command = field("cmd").replace('|', " ");
    if command.starts_with("client") {
        return None;
    }
    let idle = field("idle").parse().ok().map(Duration::from_secs);
    let state = match field("flags") {
        flags if flags.contains('b') => "blocked",
        flags if flags.contains('S') => "replica",
        flags if flags.contains('M') => "primary",
        flags if flags.contains('P') => "subscribed",
        _ if idle == Some(Duration::ZERO) => "active",
        _ => "idle",
    };
    let name = Some(field("name")).filter(|name| !name.is_empty());
    Some(Session {
        id: field("id").into(),
        user: field("user").into(),
        database: field("db").into(),
        application: name.unwrap_or(field("lib-name")).into(),
        client: field("addr").into(),
        state: state.into(),
        duration: idle,
        query: command,
        ..Session::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_blocked_clients_first_and_leaves_this_connection_out() {
        let sessions = read_clients(
            "id=3 addr=10.0.0.1:50 name= idle=9 flags=N db=0 cmd=get user=default lib-name=redis-py\n\
             id=4 addr=10.0.0.2:51 name=worker idle=70 flags=b db=2 cmd=blpop user=jobs lib-name=\n\
             id=5 addr=10.0.0.3:52 name= idle=0 flags=N db=0 cmd=client|list user=default lib-name=\n\
             id=6 addr=10.0.0.4:53 name= idle=0 flags=N db=0 cmd=config|get\n",
        );
        let shown: Vec<_> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session.application.as_str(), session.state.as_str()))
            .collect();
        assert_eq!(shown, [("4", "worker", "blocked"), ("6", "", "active"), ("3", "redis-py", "idle")]);
        assert_eq!(sessions[1].query, "config get");
    }
}
