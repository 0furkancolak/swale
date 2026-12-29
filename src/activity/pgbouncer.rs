//! PgBouncer describes itself in a database of its own, with SHOW commands instead of SQL.

use std::{collections::HashMap, time::Duration};

use anyhow::Result;

use super::{Figure, Pool, PoolerActivity, Values};
use crate::db::{QueryResult, postgres::pooler::ConsoleAnswers};

/// The console's own entry says nothing about the databases.
const CONSOLE: &str = "pgbouncer";

pub fn read(answers: &ConsoleAnswers) -> Result<PoolerActivity> {
    let pools = read_pools(&answers.pools, &answers.databases)?;
    let mut figures = summarize(&pools);
    figures.extend(read_speed(&answers.statistics)?);
    Ok(PoolerActivity { figures, pools })
}

fn read_pools(pools: &QueryResult, databases: &QueryResult) -> Result<Vec<Pool>> {
    let max_servers: HashMap<String, u64> = Values::of(databases)
        .filter_map(|values| Some((values.text("name"), values.number("pool_size").ok()?)))
        .collect();
    let mut pools = Values::of(pools)
        .filter(|values| values.optional("database") != Some(CONSOLE))
        .map(|values| {
            let database = values.text("database");
            Ok(Pool {
                user: values.text("user"),
                mode: values.text("pool_mode"),
                active_clients: values.number("cl_active")?,
                waiting_clients: values.number("cl_waiting")?,
                longest_wait: Duration::from_secs(values.number("maxwait")?)
                    + Duration::from_micros(values.number("maxwait_us")?),
                active_servers: values.number("sv_active")?,
                idle_servers: values.number("sv_idle")? + values.number("sv_used")?,
                max_servers: max_servers.get(&database).copied(),
                database,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    pools.sort_by_key(|pool| std::cmp::Reverse((pool.waiting_clients, pool.active_clients)));
    Ok(pools)
}

fn summarize(pools: &[Pool]) -> Vec<Figure> {
    let total = |count: fn(&Pool) -> u64| pools.iter().map(count).sum::<u64>();
    vec![
        Figure::new(tr!("Pool clients"), total(|pool| pool.active_clients)),
        Figure::unwanted(tr!("Clients waiting"), total(|pool| pool.waiting_clients)),
        Figure::new(tr!("Servers in use"), total(|pool| pool.active_servers)),
        Figure::new(tr!("Servers idle"), total(|pool| pool.idle_servers)),
    ]
}

/// PgBouncer averages these over its last statistics period, a minute unless it is set up otherwise.
fn read_speed(statistics: &QueryResult) -> Result<[Figure; 2]> {
    let mut queries_per_second = 0;
    let mut busy_microseconds = 0;
    for values in Values::of(statistics).filter(|values| values.optional("database") != Some(CONSOLE)) {
        let queries = values.number("avg_query_count")?;
        queries_per_second += queries;
        busy_microseconds += queries * values.number("avg_query_time")?;
    }
    let average = busy_microseconds.checked_div(queries_per_second).unwrap_or(0) as f64 / 1_000.;
    Ok([
        Figure::new(tr!("Queries per second"), queries_per_second),
        Figure::new(tr!("Average query"), tr!("%{average} ms", average = format!("{average:.1}"))),
    ])
}
