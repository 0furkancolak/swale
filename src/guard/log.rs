//! The list of changes that were sent, in a file that only this user can read. It has no values, because rows can
//! hold personal data.

use std::{
    fs,
    io::Write as _,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use serde::Serialize;

use super::{Author, Change, Place, words};
use crate::{
    connections::{data_folder, make_private_folder},
    db::Engine,
    platform,
    view::approval::visible,
};

const FILE: &str = "changes.jsonl";
const OLDER_FILE: &str = "changes.older.jsonl";
/// shortcut: the list keeps between one and two times this much, upgrade when someone needs to look further back.
const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_STATEMENTS: usize = 100;

#[derive(Serialize)]
struct Entry<'a> {
    time: String,
    connection: &'a str,
    environment: &'a str,
    database: &'a str,
    outcome: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<u64>,
    proposed_by: String,
    /// Without values.
    statements: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Written before anything goes out. When nothing follows, nobody knows how it ended.
    Sent,
    Done,
    Failed,
}

pub fn file() -> Result<PathBuf> {
    Ok(data_folder()?.join(FILE))
}

pub fn write(
    engine: Engine,
    place: &Place,
    change: &Change,
    outcome: Outcome,
    rows: Option<u64>,
) -> Result<()> {
    let statements = change.statements.iter().take(MAX_STATEMENTS);
    let entry = Entry {
        time: now(),
        connection: &place.connection.name,
        environment: place.connection.environment_label(),
        database: &place.database,
        outcome,
        rows,
        proposed_by: match &change.author {
            Author::Person => "person".to_owned(),
            Author::Assistant => "Claude".to_owned(),
            Author::Client(name) => format!("{}, over MCP", visible(name)),
        },
        statements: statements.map(|statement| words::without_values(engine, statement)).collect(),
    };
    let mut line = serde_json::to_string(&entry)?;
    line.push('\n');

    let file = file()?;
    let could_not_write = || format!("Could not write the list of changes, {}", file.display());
    if let Some(folder) = file.parent() {
        make_private_folder(folder)?;
    }
    if fs::metadata(&file).is_ok_and(|facts| facts.len() > MAX_BYTES) {
        fs::rename(&file, file.with_file_name(OLDER_FILE)).with_context(could_not_write)?;
    }
    let mut opened =
        platform::private_file().append(true).create(true).open(&file).with_context(could_not_write)?;
    opened.write_all(line.as_bytes()).with_context(could_not_write)
}

/// Such as "2026-12-25T01:50:07Z".
fn now() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, second_of_day) = (seconds / 86_400, seconds % 86_400);
    // Counts years from March, so the leap day is the last one.
    let day_of_era = (days + 719_468) % 146_097;
    let era = (days + 719_468) / 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 { month_from_march + 3 } else { month_from_march - 9 };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    let (hour, minute, second) = (second_of_day / 3_600, second_of_day / 60 % 60, second_of_day % 60);
    format!("{year}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}
