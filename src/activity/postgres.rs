use anyhow::{Context as _, Result};

use super::{Activity, Figure, MAX_SESSIONS, Session, Values, hidden_sessions_note};
use crate::db::Server;

/// One row per listed session, each with the totals, and a single row with NULLs when there are none.
/// Sessions of others have no backend_type when this login may not see them.
pub(super) const SESSIONS: &str = "
    with clients as (
        select *,
               coalesce(wait_event_type = 'Lock', false) as is_waiting,
               pid = pg_backend_pid() as is_own
        from pg_stat_activity
        where datid is not null and coalesce(backend_type, 'client backend') = 'client backend'
    ), totals as (
        select count(*) as used,
               current_setting('max_connections') as max_connections,
               count(*) filter (where state = 'active' and not is_waiting and not is_own) as active,
               count(*) filter (where is_waiting) as waiting,
               count(*) filter (where state like 'idle in transaction%') as idle_in_transaction,
               count(*) filter (where state = 'idle') as idle,
               count(*) filter (where backend_type is null) as hidden
        from clients
    )
    select totals.*, listed.*
    from totals
    left join lateral (
        select pid, usename, datname, application_name, is_waiting,
               case when is_waiting then array_to_string(pg_blocking_pids(pid), ' ') end as blocked_by,
               coalesce(host(client_addr), 'local') as client,
               case when is_waiting then 'waiting for a lock' else state end as state,
               greatest(0, extract(epoch from clock_timestamp() - since))::bigint as seconds,
               left(query, 500) as query,
               to_char(backend_start at time zone 'UTC', 'YYYYMMDDHH24MISSUS') as started,
               to_char(query_start at time zone 'UTC', 'YYYYMMDDHH24MISSUS') as query_started
        from clients
        cross join lateral (
            select case when state = 'active' then query_start
                        when state like 'idle in transaction%' then xact_start
                        else state_change end as since
        ) as state_since
        where backend_type is not null and not is_own
        order by is_waiting desc, state = 'active' desc, state = 'idle', since
        limit 200
    ) as listed on true";

pub async fn read(server: &Server) -> Result<Activity> {
    let result = server.run(SESSIONS, MAX_SESSIONS).await?;
    let totals = Values::of(&result).next().context(said!("The server did not describe its sessions"))?;
    let hidden = totals.number("hidden")?;
    let sessions: Vec<Session> = Values::of(&result).filter_map(|values| read_session(&values)).collect();

    let states = ["active", "waiting", "idle_in_transaction", "idle"];
    let mut visible = 0;
    for state in states {
        visible += totals.number(state)?;
    }
    let mut notes = Vec::new();
    if hidden > 0 {
        notes.push(hidden_sessions_note(hidden));
    }
    if visible > sessions.len() as u64 {
        notes.push(tr!(
            "The %{count} busiest of %{visible} sessions are listed.",
            count = sessions.len(),
            visible
        ));
    }
    Ok(Activity {
        figures: vec![
            Figure::used(tr!("Connections"), totals.number("used")?, totals.number("max_connections")?),
            Figure::new(tr!("Active"), totals.number("active")?),
            Figure::unwanted(tr!("Waiting for a lock"), totals.number("waiting")?),
            Figure::new(tr!("Idle in transaction"), totals.number("idle_in_transaction")?),
            Figure::new(tr!("Idle"), totals.number("idle")?),
        ],
        sessions: Some(sessions),
        notes,
        ..Activity::default()
    })
}

fn read_session(values: &Values) -> Option<Session> {
    Some(Session {
        id: values.optional("pid")?.to_owned(),
        user: values.text("usename"),
        database: values.text("datname"),
        application: values.text("application_name"),
        client: values.text("client"),
        state: values.text("state"),
        is_waiting: values.optional("is_waiting") == Some("t"),
        blocked_by: values.text("blocked_by").split_whitespace().map(str::to_owned).collect(),
        duration: values.seconds("seconds"),
        query: values.text("query"),
        started: values.text("started"),
        query_started: values.text("query_started"),
    })
}
