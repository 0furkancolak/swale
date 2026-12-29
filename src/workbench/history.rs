//! The queries that ran on a connection: one line of JSON each, the newest last.

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::files;

/// What is older is forgotten.
const MAX_ENTRIES: usize = 1_000;
/// The file is cut back only after it grew this much, not at every query.
const MAX_LINES: usize = MAX_ENTRIES + 200;
/// A pasted dump is not worth keeping whole.
const MAX_STATEMENT_BYTES: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since 1970.
    pub time: u64,
    pub database: String,
    /// As typed, so it holds the names of parameters and never their values.
    pub statement: String,
    pub milliseconds: u64,
    pub rows: Option<usize>,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct History {
    file: PathBuf,
}

impl History {
    pub fn of_connection(data_folder: &Path, connection_id: &str) -> Self {
        Self { file: data_folder.join("history").join(format!("{connection_id}.jsonl")) }
    }

    pub fn add(&self, mut entry: Entry) -> Result<()> {
        let end = entry.statement.floor_char_boundary(MAX_STATEMENT_BYTES);
        entry.statement.truncate(end);
        files::append(&self.file, &format!("{}\n", serde_json::to_string(&entry)?))?;
        let content = files::read(&self.file)?.unwrap_or_default();
        let line_count = content.lines().count();
        if line_count > MAX_LINES {
            let kept = content.split_inclusive('\n').skip(line_count - MAX_ENTRIES);
            files::write(&self.file, &kept.collect::<String>())?;
        }
        Ok(())
    }

    /// The newest first. A line that a crash cut in half is left out.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let content = files::read(&self.file)?.unwrap_or_default();
        let entries = content.lines().rev().filter_map(|line| serde_json::from_str(line).ok());
        Ok(entries.take(MAX_ENTRIES).collect())
    }

    pub fn clear(&self) -> Result<()> {
        files::remove(&self.file)
    }
}

/// Whether the statement or its error has every word of `search`.
pub fn matches(entry: &Entry, search: &str) -> bool {
    let text = format!("{}\n{}", entry.statement, entry.error.as_deref().unwrap_or_default()).to_lowercase();
    search.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

/// In seconds since 1970.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// How long ago, in the largest unit that fits.
pub fn age(time: u64, now: u64) -> String {
    let seconds = now.saturating_sub(time);
    match seconds {
        0..60 => tr!("now"),
        60..3_600 => tr!("%{seconds} min ago", seconds = seconds / 60),
        3_600..86_400 => tr!("%{hours} h ago", hours = seconds / 3_600),
        _ => tr!("%{days} d ago", days = seconds / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::*;

    fn entry(number: usize) -> Entry {
        Entry {
            time: number as u64,
            database: "shop".into(),
            statement: format!("select {number}\nfrom Orders"),
            milliseconds: 3,
            rows: Some(1),
            error: None,
        }
    }

    #[test]
    fn keeps_the_newest_for_this_user_only() {
        let folder = env::temp_dir().join(format!("swale-history-{}", std::process::id()));
        let history = History::of_connection(&folder, "a1");
        assert_eq!(history.entries().unwrap(), []);
        let lines: String =
            (0..MAX_LINES).map(|n| format!("{}\n", serde_json::to_string(&entry(n)).unwrap())).collect();
        files::write(&history.file, &lines).unwrap();
        history.add(entry(MAX_LINES)).unwrap();
        files::append(&history.file, "{\"time\": 1, \"sta").unwrap();

        let entries = history.entries().unwrap();
        assert_eq!(entries.first(), Some(&entry(MAX_LINES)));
        assert_eq!(entries.last(), Some(&entry(MAX_LINES + 1 - MAX_ENTRIES)));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(&history.file).unwrap().permissions().mode() & 0o777, 0o600);
        }

        history.clear().unwrap();
        history.clear().unwrap();
        assert_eq!(history.entries().unwrap(), []);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn finds_every_word_in_any_case() {
        assert!(matches(&entry(7), "ORDERS 7"));
        assert!(!matches(&entry(7), "orders 8"));
        assert_eq!([age(100, 90), age(0, 3_700), age(0, 200_000)], ["now", "1 h ago", "2 d ago"]);
    }
}
