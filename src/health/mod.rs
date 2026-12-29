//! Looks for known problems in a database. It only reads: a fix is text for a person to judge and run.

mod mysql;
mod postgres;

use anyhow::Result;

use crate::{
    db::{Engine, Server},
    language::translate,
};

/// More of the same problem is a count, not a longer list.
const MAX_FINDINGS: usize = 50;
/// Before the inside of TimescaleDB is left out, which can be hundreds of chunks.
const MAX_READ: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Data or availability is at stake.
    Urgent,
    /// Costs speed, space or safety.
    Advice,
}

#[derive(Debug)]
pub struct Check {
    pub severity: Severity,
    pub title: &'static str,
    /// Why it matters.
    pub reason: &'static str,
    /// Returns one row per problem: where it is, what was seen, and a statement that fixes it or NULL.
    statement: &'static str,
}

#[derive(Debug)]
pub struct Finding {
    pub place: String,
    pub detail: String,
    pub fix: Option<String>,
}

/// What the checks write, with names for what the server fills in. The first that fits counts.
const SEEN: &[&str] = &[
    phrase!("Session %{session}"),
    phrase!("Waiting for session %{session}: %{query}"),
    phrase!("%{state}, open for %{minutes} minutes: %{query}"),
    phrase!("Open for %{minutes} minutes"),
    phrase!("%{count} million of 2,147 million used"),
    phrase!("%{percent}% of its numbers are used"),
    phrase!("%{scans} full reads of about %{rows} rows, %{by_index} by index"),
    phrase!("%{deleted} deleted, %{live} live"),
    phrase!("About %{count} rows"),
    phrase!("Row count unknown"),
    phrase!("Same as %{index}, %{size}"),
    phrase!("Covered by %{index}"),
    phrase!("Unused since the server started"),
    phrase!("Uses %{what}"),
    phrase!("On %{table}"),
    phrase!("%{key}, on %{columns}"),
];

/// A place or a detail in the language of the window. The server writes them in English, and so Claude gets them.
pub fn shown(seen: &str) -> String {
    let fitting = SEEN.iter().find_map(|english| Some((english, values_in(seen, english)?)));
    fitting.map_or_else(|| seen.to_owned(), |(english, values)| translate(english, &values))
}

/// What stands for each name in `english`, or None when the text is another one.
fn values_in(text: &str, english: &'static str) -> Option<Vec<(&'static str, String)>> {
    let (mut text, mut english) = (text, english);
    let mut values = Vec::new();
    while let Some((before, after)) = english.split_once("%{") {
        text = text.strip_prefix(before)?;
        let (name, after) = after.split_once('}')?;
        let next = after.split("%{").next().unwrap_or_default();
        let end = if next.is_empty() { text.len() } else { text.find(next)? };
        values.push((name, text[..end].to_owned()));
        (text, english) = (&text[end..], after);
    }
    (text == english).then_some(values)
}

#[derive(Debug)]
pub struct Findings {
    pub list: Vec<Finding>,
    pub has_more: bool,
}

pub struct CheckResult {
    pub check: &'static Check,
    pub findings: Result<Findings>,
}

pub fn checks(engine: Engine) -> &'static [Check] {
    match engine {
        Engine::Postgres => postgres::CHECKS,
        Engine::MySql => mysql::CHECKS,
        Engine::ClickHouse
        | Engine::Redis
        | Engine::Qdrant
        | Engine::Sqlite
        | Engine::MongoDb
        | Engine::SqlServer
        | Engine::Cassandra
        | Engine::Elasticsearch => &[],
    }
}

/// One after another, so a busy server gets one more query at a time and not a dozen.
/// A check that fails, for example for lack of rights, does not stop the others.
pub async fn examine(server: &Server) -> Vec<CheckResult> {
    let mut results = Vec::new();
    for check in checks(server.engine()) {
        results.push(CheckResult { check, findings: find(server, check).await });
    }
    results
}

async fn find(server: &Server, check: &Check) -> Result<Findings> {
    let result = server.run(check.statement, MAX_READ).await?;
    let list = result.rows.into_iter().map(|row| {
        let mut values = row.into_iter();
        let mut next_value = || values.next().flatten();
        Finding {
            place: next_value().unwrap_or_default(),
            detail: next_value().unwrap_or_default(),
            fix: next_value(),
        }
    });
    // The inside of TimescaleDB. What is wrong with a hypertable is said once and not for each of its chunks.
    let is_own = |finding: &Finding| !finding.place.starts_with("_timescaledb_");
    let mut list: Vec<Finding> = list.filter(is_own).collect();
    let has_more = result.is_cut || list.len() > MAX_FINDINGS;
    list.truncate(MAX_FINDINGS);
    Ok(Findings { list, has_more })
}

/// The checks that found something, the urgent ones first.
pub fn problems(results: &[CheckResult]) -> Vec<&CheckResult> {
    let found =
        |result: &&CheckResult| result.findings.as_ref().is_ok_and(|findings| !findings.list.is_empty());
    let mut problems: Vec<&CheckResult> = results.iter().filter(found).collect();
    problems.sort_by_key(|problem| problem.check.severity);
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_server_filled_in_is_found_again() {
        let seen = "Waiting for session 12, 13: select 'a: b'";
        let expected = vec![("session", "12, 13".to_owned()), ("query", "select 'a: b'".to_owned())];
        assert_eq!(values_in(seen, SEEN[1]), Some(expected));
        let percent = values_in("81% of its numbers are used", "%{percent}% of its numbers are used");
        assert_eq!(percent, Some(vec![("percent", "81".to_owned())]));
        // Without a language of its own every text comes back as it was.
        for text in [seen, "81% of its numbers are used", "Row count unknown", "public.orders"] {
            assert_eq!(shown(text), text);
        }
    }
}
