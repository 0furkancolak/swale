//! The statements that cost a server the most time, from what the server itself wrote down. It only reads.

use anyhow::Result;

use crate::db::{Engine, Server};

const MAX_QUERIES: usize = 50;

#[derive(Debug, PartialEq, Eq)]
pub struct SlowQuery {
    pub text: String,
    runs: String,
    /// Milliseconds.
    each: String,
    all: String,
}

impl SlowQuery {
    /// Such as "120 times, 45 ms each, 5400 ms in all".
    pub fn detail(&self) -> String {
        let times = if self.runs == "1" { tr!("Once") } else { tr!("%{count} times", count = self.runs) };
        tr!("%{times}, %{each} ms each, %{all} ms in all", times, each = self.each, all = self.all)
    }
}

/// Each gives the text, how often it ran, and the milliseconds of one run and of all.
fn statement(engine: Engine) -> Option<&'static str> {
    Some(match engine {
        // The names of the columns are the ones since PostgreSQL 13.
        Engine::Postgres => {
            "select query, calls, round(mean_exec_time::numeric, 1), round(total_exec_time::numeric)
             from pg_stat_statements
             where dbid = (select oid from pg_database where datname = current_database())
             order by total_exec_time desc limit 50"
        }
        Engine::MySql => {
            "select digest_text, count_star, round(avg_timer_wait / 1000000000, 1),
                    round(sum_timer_wait / 1000000000)
             from performance_schema.events_statements_summary_by_digest
             where schema_name = database() and digest_text is not null
             order by sum_timer_wait desc limit 50"
        }
        Engine::ClickHouse => {
            "select any(query), count(), round(avg(query_duration_ms), 1), sum(query_duration_ms)
             from system.query_log
             where type = 'QueryFinish' and event_date >= today() - 7 and current_database = currentDatabase()
             group by normalized_query_hash order by sum(query_duration_ms) desc limit 50"
        }
        _ => return None,
    })
}

pub fn is_available(engine: Engine) -> bool {
    statement(engine).is_some()
}

/// What the person can do when the server keeps no such list, or does not show it.
pub fn how_to_turn_on(engine: Engine) -> String {
    match engine {
        Engine::Postgres => {
            tr!(
                "PostgreSQL keeps this list with an extension. Add pg_stat_statements to shared_preload_libraries, \
             restart the server, and run CREATE EXTENSION pg_stat_statements."
            )
        }
        Engine::MySql => {
            tr!("MySQL keeps this list in performance_schema, and the login needs the right to read it.")
        }
        _ => tr!("ClickHouse keeps this list in system.query_log, and the login needs the right to read it."),
    }
}

pub async fn read(server: &Server) -> Result<Vec<SlowQuery>> {
    let Some(statement) = statement(server.engine()) else { return Ok(Vec::new()) };
    let result = server.run(statement, MAX_QUERIES).await?;
    let queries = result.rows.into_iter().filter_map(|row| {
        let mut values = row.into_iter().map(Option::unwrap_or_default);
        let mut next = || values.next().unwrap_or_default();
        let query = SlowQuery { text: next(), runs: next(), each: next(), all: next() };
        (!query.text.trim().is_empty()).then_some(query)
    });
    Ok(queries.collect())
}
