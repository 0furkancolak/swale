//! Looks for known problems in a database. It only reads: a fix is text for a person to judge and run.

mod mysql;
mod postgres;

use anyhow::Result;

use crate::db::{Engine, Server};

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
