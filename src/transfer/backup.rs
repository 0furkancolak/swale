//! Backups with the tools of the engines themselves, which know every detail of their databases.

use std::{
    fs,
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};

use super::{
    file::Progress,
    prompted::{self, Pipe},
    run_script::digest_of,
    tools::{Login, Tool},
};
use crate::{
    db::{Engine, Server},
    guard::Approval,
    platform,
};

/// What to do with tables that the database has already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existing {
    /// The restore fails and changes nothing when one is in the way.
    Keep,
    Replace,
}

/// Writes the whole database to a file that is only there when it is complete. Blocks.
///
/// PostgreSQL gets its own compressed format, which `restore` reads. MySQL gets SQL, which `run_script` reads.
pub fn back_up(
    tool: &Tool,
    login: &Login,
    password: Option<&str>,
    path: &Path,
    progress: &Progress,
) -> Result<u64> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    // Made here, so that only this user can read what the tool writes into it.
    create_private(&part)?;
    let written = run_dump(tool, login, password, &part, progress).and_then(|()| {
        let size = part.metadata()?.len();
        ensure!(size > 0, said!("The tool wrote nothing"));
        fs::rename(&part, path).with_context(|| said!("Could not save %{path}", path = path.display()))?;
        Ok(size)
    });
    if written.is_err() {
        _ = fs::remove_file(&part);
    }
    written
}

fn create_private(path: &Path) -> Result<()> {
    platform::private_file()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| said!("Could not create %{path}", path = path.display()))?;
    Ok(())
}

fn run_dump(
    tool: &Tool,
    login: &Login,
    password: Option<&str>,
    part: &Path,
    progress: &Progress,
) -> Result<()> {
    let mut arguments = match login.engine() {
        Engine::Postgres => {
            let mut arguments = login.postgres_arguments();
            arguments.extend(["--format=custom".to_owned(), format!("--file={}", part.display())]);
            arguments.push(if password.is_some() { "--password" } else { "--no-password" }.into());
            arguments
        }
        _ => {
            let mut arguments = login.mysql_arguments();
            if password.is_some() {
                // Without a value it asks.
                arguments.push("--password".into());
            }
            let complete = ["--single-transaction", "--routines", "--triggers", "--events", "--hex-blob"];
            arguments.extend(complete.map(str::to_owned));
            if !login.is_mariadb() {
                // Both need rights that a backup of one database should not.
                arguments.extend(["--no-tablespaces", "--set-gtid-purged=OFF"].map(str::to_owned));
            }
            arguments.push(format!("--result-file={}", part.display()));
            arguments
        }
    };
    if login.engine() == Engine::MySql {
        // After this a name is never read as an option.
        arguments.extend(["--".to_owned(), login.database.clone()]);
    }
    prompted::run(tool.path.as_os_str(), &arguments, password, Pipe::None, || {
        let written = part.metadata().map_or(0, |metadata| metadata.len());
        progress.bytes_read.store(written, std::sync::atomic::Ordering::Relaxed);
        progress.is_stopped()
    })
}

/// A backup file of PostgreSQL that was looked at.
pub struct Backup {
    path: PathBuf,
    digest: String,
    pub size: u64,
}

impl Backup {
    /// Blocks.
    pub fn open(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| said!("Could not open %{path}", path = path.display()))?;
        let mut start = [0; 5];
        let is_backup = std::io::Read::read_exact(&mut file, &mut start).is_ok() && &start == b"PGDMP";
        ensure!(is_backup, said!("This is not a backup that pg_dump made in its own format"));
        Ok(Self { path: path.to_owned(), digest: digest_of(&mut file)?, size: file.metadata()?.len() })
    }

    /// Replacing existing tables destroys them, and what is in the file cannot be judged, so this always takes
    /// the class of what destroys.
    pub fn statements_to_approve(&self, login: &Login, existing: Existing) -> Vec<String> {
        let action = match existing {
            Existing::Keep => "Restore into",
            Existing::Replace => "Drop what the backup holds and restore it in",
        };
        vec![format!(
            "{action} {}: {}, {} bytes, SHA-256 {}",
            login.database,
            self.path.display(),
            self.size,
            self.digest
        )]
    }

    /// Everything or nothing. Blocks.
    pub fn restore(
        &self,
        tool: &Tool,
        login: &Login,
        password: Option<&str>,
        existing: Existing,
        approval: Approval,
        server: &Server,
        progress: &Progress,
    ) -> Result<()> {
        let approved = approval.redeem(server)?;
        approved.covers(&self.statements_to_approve(login, existing))?;
        approved.loss_accepted()?;
        let digest = digest_of(&mut File::open(&self.path)?)?;
        ensure!(
            digest == self.digest,
            said!("The file changed since it was approved, so nothing was restored")
        );
        let mut arguments = login.postgres_arguments();
        arguments.extend(["--single-transaction", "--exit-on-error", "--no-owner"].map(str::to_owned));
        if existing == Existing::Replace {
            arguments.extend(["--clean", "--if-exists"].map(str::to_owned));
        }
        arguments.push(if password.is_some() { "--password" } else { "--no-password" }.into());
        arguments.extend(["--".to_owned(), self.path.display().to_string()]);
        let restored =
            prompted::run(tool.path.as_os_str(), &arguments, password, Pipe::None, || progress.is_stopped());
        approved.finish(&restored, None);
        restored.context(said!("Nothing was restored"))
    }
}
