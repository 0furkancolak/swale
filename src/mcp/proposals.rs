//! Statements that clients would like to run. They wait here until the person looks at them.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::connections::{data_folder, write_private_file};

/// A person has to be able to read it.
pub const MAX_CHARS: usize = 20_000;
/// Nobody goes through more, and a client in a loop must not fill the disk.
const MAX_WAITING: usize = 50;
const EXTENSION: &str = "json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub id: String,
    pub connection_id: String,
    /// Empty for the one that the connection opens.
    pub database: String,
    pub statement: String,
    /// Why, in the client's words.
    pub reason: String,
    pub client: String,
}

impl Proposal {
    pub fn new(
        connection_id: String,
        database: String,
        statement: String,
        reason: String,
        client: String,
    ) -> Self {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let id = format!("{:032x}-{}", since_epoch.as_nanos(), std::process::id());
        Self { id, connection_id, database, statement, reason, client }
    }
}

pub fn folder() -> Result<PathBuf> {
    Ok(data_folder()?.join("proposals"))
}

/// The oldest first. A file that cannot be read is left out, because anyone running as this user can put one there.
pub fn list(folder: &Path) -> Result<Vec<Proposal>> {
    let mut proposals: Vec<Proposal> = files(folder)?
        .iter()
        .filter_map(|file| {
            let proposal: Proposal = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
            // The name is what gets deleted later, so it has to be the one that was read.
            (file.file_stem()?.to_str()? == proposal.id).then_some(proposal)
        })
        .collect();
    proposals.sort_by(|one, other| one.id.cmp(&other.id));
    Ok(proposals)
}

pub fn add(folder: &Path, proposal: &Proposal) -> Result<()> {
    if proposal.statement.trim().is_empty() {
        bail!("The statement is empty");
    }
    if proposal.statement.chars().count() > MAX_CHARS || proposal.reason.chars().count() > MAX_CHARS {
        bail!("This is too long for a person to review. Propose smaller steps");
    }
    if files(folder)?.len() >= MAX_WAITING {
        bail!("{MAX_WAITING} proposals already wait for the person. Ask them to look at those first");
    }
    write_private_file(&file_of(folder, &proposal.id), &serde_json::to_vec_pretty(proposal)?)
}

pub fn remove(folder: &Path, proposal: &Proposal) -> Result<()> {
    match fs::remove_file(file_of(folder, &proposal.id)) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).context("Could not remove the proposal")
        }
        _ => Ok(()),
    }
}

fn file_of(folder: &Path, id: &str) -> PathBuf {
    // `list` only gives ids that are the name of a file, so none leads out of the folder.
    folder.join(id).with_added_extension(EXTENSION)
}

fn files(folder: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.context("Could not read the proposals")?,
    };
    let files = entries.filter_map(|entry| Some(entry.ok()?.path()));
    Ok(files.filter(|file| file.extension().is_some_and(|extension| extension == EXTENSION)).collect())
}
