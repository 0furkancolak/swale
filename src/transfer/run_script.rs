//! Runs a `.sql` file, however large. The file is read once to say what it holds, and the approval counts for
//! exactly that content.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, Read, Seek as _},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context as _, Result, bail, ensure};
use bytes::Bytes;
use futures_util::{SinkExt as _, pin_mut};
use sha2::{Digest as _, Sha256};

use super::{
    file::Progress,
    load::BATCH_BYTES,
    script::{ScriptReader, Statement},
};
use crate::{
    admin::session::Session,
    db::{Engine, Server, postgres},
    guard::Approval,
};

/// Up to here the review shows every statement. A longer file is named by its content.
const SHOWN_BYTES: u64 = 64 * 1024;

/// A file that was read to its end and can be split into statements.
pub struct Script {
    file: File,
    engine: Engine,
    pub size: u64,
    digest: String,
    /// How often each kind of statement occurs, such as "CREATE TABLE".
    pub kinds: BTreeMap<String, u64>,
    pub statements: u64,
    /// Handles its own transactions, or holds something that no transaction can.
    pub runs_in_pieces: Option<String>,
    shown: Option<Vec<String>>,
}

#[derive(Debug, Default)]
pub struct ScriptProgress {
    pub file: Progress,
    pub statements_run: AtomicU64,
}

struct Hashing<Input> {
    input: Input,
    hash: Sha256,
}

impl<Input: Read> Read for Hashing<Input> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.input.read(buffer)?;
        self.hash.update(&buffer[..read]);
        Ok(read)
    }
}

impl Script {
    /// Blocks, so it needs a thread of its own.
    pub fn read(path: &Path, engine: Engine, progress: &Progress) -> Result<Self> {
        ensure!(
            matches!(engine, Engine::Postgres | Engine::MySql),
            said!("Swale cannot run files on %{engine} yet", engine = engine.label())
        );
        let file =
            File::open(path).with_context(|| said!("Could not open %{path}", path = path.display()))?;
        let size = file.metadata()?.len();
        let mut hashing = Hashing { input: file.try_clone()?, hash: Sha256::new() };
        let mut reader = ScriptReader::new(BufReader::with_capacity(BATCH_BYTES, &mut hashing), engine);
        let mut kinds = BTreeMap::new();
        let mut statements = 0;
        let mut runs_in_pieces = None;
        let mut shown = Vec::new();
        while let Some(statement) = reader.next_statement()? {
            if progress.is_stopped() {
                bail!(said!("Stopped"));
            }
            statements += 1;
            let kind = kind_of(&statement.text);
            if runs_in_pieces.is_none() && ends_transaction(engine, &kind, &statement.text) {
                runs_in_pieces = Some(tr!("%{kind} at line %{line}", kind, line = statement.line));
            }
            *kinds.entry(kind).or_insert(0) += 1;
            if is_copy_from_stdin(engine, &statement.text) {
                while reader.next_copy_line()?.is_some() {}
            }
            if size <= SHOWN_BYTES {
                shown.push(statement.text);
            }
            progress.bytes_read.store(reader.bytes_read, Ordering::Relaxed);
        }
        ensure!(statements > 0, said!("There is no statement in this file"));
        drop(reader);
        let digest = hex(hashing.hash);
        let has_rows = kinds.contains_key("COPY");
        Ok(Self {
            file,
            engine,
            size,
            digest,
            kinds,
            statements,
            runs_in_pieces,
            shown: (size <= SHOWN_BYTES && !has_rows).then_some(shown),
        })
    }

    /// What a person approves. A large file cannot be judged statement by statement, so it is named by its
    /// content, which counts as destroying.
    pub fn statements_to_approve(&self) -> Vec<String> {
        if let Some(shown) = &self.shown {
            return shown.clone();
        }
        let kinds: Vec<String> = self.kinds.iter().map(|(kind, count)| format!("{count} {kind}")).collect();
        vec![format!(
            "Run {} statements from a file of {} bytes: {}. SHA-256 {}",
            self.statements,
            self.size,
            kinds.join(", "),
            self.digest
        )]
    }

    /// Everything or nothing when the file allows it. Otherwise it ends at the first error, and what ran stays.
    pub async fn run(
        mut self,
        server: &Server,
        approval: Approval,
        progress: &ScriptProgress,
    ) -> Result<u64> {
        let approved = approval.redeem(server)?;
        approved.covers(&self.statements_to_approve())?;
        approved.loss_accepted()?;
        let ran = self.run_approved(server, progress).await;
        approved.finish(&ran, None);
        ran
    }

    async fn run_approved(&mut self, server: &Server, progress: &ScriptProgress) -> Result<u64> {
        ensure!(server.engine() == self.engine, said!("The file was read for another engine"));
        self.check_content()?;
        let is_one_transaction = self.is_one_transaction();
        let mut session = Session::open(server).await?;
        if is_one_transaction {
            session.begin().await?;
        }
        let ran = self.run_all(&mut session, progress).await;
        let count = progress.statements_run.load(Ordering::Relaxed);
        match ran {
            Ok(()) => {
                if is_one_transaction {
                    session.commit().await?;
                }
                Ok(count)
            }
            Err(error) if is_one_transaction => {
                _ = session.rollback().await;
                Err(error.context(said!("Nothing was changed")))
            }
            Err(error) => Err(error.context(said!("The %{count} statements before it stay", count))),
        }
    }

    pub fn is_one_transaction(&self) -> bool {
        self.engine == Engine::Postgres && self.runs_in_pieces.is_none()
    }

    /// The file may have been saved again since it was approved.
    fn check_content(&mut self) -> Result<()> {
        let digest = digest_of(&mut self.file)?;
        ensure!(digest == self.digest, said!("The file changed since it was approved, so nothing ran"));
        self.file.rewind()?;
        Ok(())
    }

    async fn run_all(&self, session: &mut Session, progress: &ScriptProgress) -> Result<()> {
        let mut reader = ScriptReader::new(BufReader::with_capacity(BATCH_BYTES, &self.file), self.engine);
        while let Some(statement) = reader.next_statement()? {
            if progress.file.is_stopped() {
                bail!(said!("Stopped"));
            }
            let line = statement.line;
            run_one(session, &mut reader, self.engine, statement)
                .await
                .with_context(|| said!("The statement at line %{line} failed", line))?;
            progress.statements_run.fetch_add(1, Ordering::Relaxed);
            progress.file.bytes_read.store(reader.bytes_read, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Names a file by its whole content. Blocks.
pub(super) fn digest_of(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut hashing = Hashing { input: file, hash: Sha256::new() };
    std::io::copy(&mut hashing, &mut std::io::sink())?;
    Ok(hex(hashing.hash))
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn run_one<Input: std::io::BufRead>(
    session: &mut Session,
    reader: &mut ScriptReader<Input>,
    engine: Engine,
    statement: Statement,
) -> Result<()> {
    if let Session::Postgres(client) = &mut *session
        && is_copy_from_stdin(engine, &statement.text)
    {
        let sink = client.copy_in::<_, Bytes>(&statement.text).await.map_err(postgres::describe)?;
        pin_mut!(sink);
        let mut rows = Vec::new();
        while let Some(line) = reader.next_copy_line()? {
            rows.extend_from_slice(&line);
            if rows.len() >= BATCH_BYTES {
                sink.send(Bytes::from(std::mem::take(&mut rows))).await.map_err(postgres::describe)?;
            }
        }
        sink.send(Bytes::from(rows)).await.map_err(postgres::describe)?;
        sink.finish().await.map_err(postgres::describe)?;
        return Ok(());
    }
    session.execute(&statement.text).await
}

/// The first two words, or one for statements where the second is only a name.
fn kind_of(statement: &str) -> String {
    let mut words = statement
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .flat_map(str::split_whitespace)
        .map(|word| word.trim_end_matches([';', '(']).to_ascii_uppercase());
    let first = words.next().unwrap_or_default();
    match first.as_str() {
        "CREATE" | "ALTER" | "DROP" | "COMMENT" => {
            let noise = ["OR", "REPLACE", "UNIQUE", "TEMP", "TEMPORARY", "UNLOGGED", "ON"];
            let second = words.find(|word| !noise.contains(&word.as_str())).unwrap_or_default();
            if first == "COMMENT" { first } else { format!("{first} {second}") }
        }
        _ => first,
    }
}

/// Statements that the server refuses inside a transaction, or that begin and end one themselves.
fn ends_transaction(engine: Engine, kind: &str, text: &str) -> bool {
    const OWN: [&str; 9] =
        ["BEGIN", "START", "COMMIT", "ROLLBACK", "END", "ABORT", "SAVEPOINT", "VACUUM", "CLUSTER"];
    const ALONE: [&str; 6] = [
        "CREATE DATABASE",
        "DROP DATABASE",
        "ALTER SYSTEM",
        "CREATE TABLESPACE",
        "DROP TABLESPACE",
        "REINDEX",
    ];
    engine == Engine::MySql
        || OWN.contains(&kind)
        || ALONE.contains(&kind)
        || (kind.ends_with(" INDEX") && text.to_ascii_uppercase().contains("CONCURRENTLY"))
}

fn is_copy_from_stdin(engine: Engine, statement: &str) -> bool {
    engine == Engine::Postgres && kind_of(statement) == "COPY" && {
        let words: Vec<String> = statement.split_whitespace().map(str::to_ascii_uppercase).collect();
        words.windows(2).any(|pair| pair[0] == "FROM" && pair[1].trim_end_matches(';') == "STDIN")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_kind_of_a_statement() {
        assert_eq!(kind_of("-- note\ncreate or replace view v as select 1"), "CREATE VIEW");
        assert_eq!(kind_of("CREATE UNIQUE INDEX CONCURRENTLY a ON b (c)"), "CREATE INDEX");
        assert_eq!(kind_of("insert into a values (1)"), "INSERT");
        assert!(ends_transaction(Engine::Postgres, "CREATE INDEX", "create index concurrently a on b (c)"));
        assert!(!ends_transaction(Engine::Postgres, "CREATE INDEX", "create index a on b (c)"));
        assert!(is_copy_from_stdin(Engine::Postgres, "COPY public.a (b) FROM stdin"));
        assert!(!is_copy_from_stdin(Engine::Postgres, "COPY a TO STDOUT"));
    }
}
