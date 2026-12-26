//! What clients may see besides connections, and how to add Swale to a client.

use std::{env, fs};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::connections::{data_folder, write_private_file};

const FILE: &str = "clients.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Saved designs belong to no connection, so they have a switch of their own.
    pub shows_designs: bool,
}

impl Settings {
    /// Whatever cannot be read is off.
    pub fn load() -> Self {
        let content = data_folder().ok().and_then(|folder| fs::read(folder.join(FILE)).ok());
        content.and_then(|content| serde_json::from_slice(&content).ok()).unwrap_or_default()
    }

    pub fn save(self) -> Result<()> {
        write_private_file(&data_folder()?.join(FILE), &serde_json::to_vec_pretty(&self)?)
    }
}

/// The line that adds Swale to Claude Code, and the one for Codex.
pub fn setup_commands() -> Result<[(&'static str, String); 2]> {
    let program = env::current_exe().context("Swale does not know where it is installed")?;
    let program = program.to_string_lossy();
    // No name of a file on Windows can hold a double quote.
    let program = if cfg!(windows) {
        format!("\"{program}\"")
    } else {
        format!("'{}'", program.replace('\'', r"'\''"))
    };
    Ok([
        ("Claude Code", format!("claude mcp add --scope user swale -- {program} mcp")),
        ("Codex", format!("codex mcp add swale -- {program} mcp")),
    ])
}
