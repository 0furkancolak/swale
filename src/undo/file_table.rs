//! Keeps a table that is dropped from an SQLite file row by row, because no tool of SQLite copies a single table.

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    CannotBeKept, Loss, Outlook, Proof,
    back::{self, CHANGED_MEANWHILE, OtherShape, Preview, Previewing, STATEMENT_BYTES},
    dropped::Object,
    effects::MAX_CHAINED_ROWS,
    facts::{self, TableFacts},
    keeping::{Keeping, Lock, Pages, amount, rows_by_key},
    record::{Fingerprint, Header, KeptRow, KeptTable},
    statement::find_table,
    store::{Reader, Store, size},
    structure::Structure,
};
use crate::{
    db::edit::{Dialect, SqlSession},
    guard::read_tokens,
};

/// The statements around the rows, as the file has them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileTable {
    create: String,
    /// The indexes, the last number that the table gave to a row, and then the triggers.
    complete: Vec<String>,
}

async fn find(session: &mut impl SqlSession, written: &str) -> Result<(KeptTable, FileTable)> {
    let (schema, name) = find_table(session, written).await?;
    let TableFacts { kept, referenced_by, .. } = facts::read(session, &schema, &name).await?;
    if let Some(other) = referenced_by.iter().find(|other| !other.table.eq_ignore_ascii_case(&name)) {
        let reason =
            tr!("Rows of %{table} refer to %{name}, and would change with it.", table = other.table, name);
        bail!(CannotBeKept::because(reason));
    }
    let quoted = format!("'{}'", name.replace('\'', "''"));
    let about = session
        .rows(&format!(
            "SELECT type, sql FROM sqlite_schema WHERE lower(tbl_name) = lower({quoted}) AND sql IS NOT NULL
             ORDER BY rowid"
        ))
        .await?;
    let of_kind = |kind: &str| {
        let own = about.iter().filter(|row| row.first().and_then(Option::as_deref) == Some(kind));
        own.filter_map(|row| row.get(1).cloned().flatten()).collect::<Vec<_>>()
    };
    let create = of_kind("table").pop().context(said!("The file does not say how the table was made"))?;
    let mut complete = of_kind("index");
    let tokens = read_tokens(crate::db::Engine::Sqlite, &create).unwrap_or_default();
    if tokens.iter().any(|(token, _)| token.is_word("AUTOINCREMENT")) {
        let last = format!("SELECT seq FROM sqlite_sequence WHERE name = {quoted}");
        if let Some(last) = session.rows(&last).await?.pop().and_then(|mut row| row.pop().flatten()) {
            complete.push(format!("DELETE FROM sqlite_sequence WHERE name = {quoted}"));
            complete.push(format!("INSERT INTO sqlite_sequence (name, seq) VALUES ({quoted}, {last})"));
        }
    }
    complete.extend(of_kind("trigger"));
    Ok((kept, FileTable { create, complete }))
}

/// What the review can promise. Only reads.
pub(super) async fn outlook(session: &mut impl SqlSession, store: &Store, written: &str) -> Result<Outlook> {
    let (kept, _) = find(session, written).await?;
    let amount = amount(session, &kept, "1 = 1").await?;
    let room = store.room()?;
    if amount.bytes / 4 > room {
        let reason = tr!(
            "The table is %{bytes}, and there is room for %{room}.",
            bytes = size(amount.bytes),
            room = size(room)
        );
        let lost = vec![tr!("The table %{kept} with %{rows} rows", kept = kept.name, rows = amount.rows)];
        return Ok(Outlook::CannotBeUndone(Loss { reason, lost, needs_room: true }));
    }
    Ok(Outlook::kept(Vec::new()))
}

/// The caller has begun the transaction, which locks the file, and ends it.
pub(super) async fn drop_table<'a>(
    session: &mut impl SqlSession,
    statement: &str,
    written: &str,
    keeping: &Keeping<'a>,
    undoes: &[String],
) -> Result<Proof<'a>> {
    let (kept, table) = find(session, written).await?;
    let mut record = keeping.structure_record(kept.clone(), Structure::FileTableDropped(table))?;
    let mut pages = Pages::start(session, &kept, "1 = 1").await?;
    while let Some(rows) = pages.next(session).await? {
        for cells in rows {
            if let Some(record) = &mut record {
                record.keep(&KeptRow::of_deletion(0, &kept, cells))?;
            }
        }
    }
    session.execute(statement).await?;
    keeping.finish_record(record, undoes)
}

struct Rows(Reader);

impl Rows {
    fn of(store: &Store, id: &str) -> Result<Self> {
        let mut reader = store.read(id)?;
        reader.line::<Header>()?.context(said!("The record of this change is empty"))?;
        Ok(Self(reader))
    }

    /// As many as one statement takes. Empty at the end.
    fn next(&mut self) -> Result<Vec<KeptRow>> {
        let mut batch: Vec<KeptRow> = Vec::new();
        let mut bytes = 0;
        while (batch.len() as u64) < MAX_CHAINED_ROWS && bytes < STATEMENT_BYTES {
            let Some(row) = self.0.line::<KeptRow>()? else { break };
            bytes += row.old.iter().filter_map(|(_, value)| value.as_ref()).map(String::len).sum::<usize>();
            batch.push(row);
        }
        Ok(batch)
    }
}

pub(super) fn preview(
    dialect: &impl Dialect,
    store: &Store,
    id: &str,
    kept: &KeptTable,
    table: &FileTable,
) -> Result<Preview> {
    let mut preview = Previewing::default();
    preview.add(table.create.clone());
    let mut rows = Rows::of(store, id)?;
    loop {
        let batch = rows.next()?;
        if batch.is_empty() {
            break;
        }
        for statement in back::statements(dialect, kept, &batch)? {
            preview.add(statement);
        }
    }
    for statement in &table.complete {
        preview.add(statement.clone());
    }
    Ok(preview.finish())
}

/// The caller has begun the transaction and ends it.
pub(super) async fn go<'a>(
    session: &mut impl SqlSession,
    store: &Store,
    id: &str,
    kept: &KeptTable,
    table: &FileTable,
    approved: &Preview,
    keeping: &Keeping<'a>,
) -> Result<Proof<'a>> {
    check_name(session, &kept.name).await?;
    // Rows of the table may refer to each other.
    session.execute("PRAGMA defer_foreign_keys = ON").await?;
    let mut sent = Previewing::default();
    session.execute(&table.create).await?;
    sent.add(table.create.clone());
    let now = facts::read(session, &kept.schema, &kept.name).await?.kept;
    ensure!(now == *kept, said!("The table did not come back as it was, so nothing was undone"));
    let mut rows = Rows::of(store, id)?;
    loop {
        let batch = rows.next()?;
        if batch.is_empty() {
            break;
        }
        for statement in back::statements(session.dialect(), kept, &batch)? {
            session.execute(&statement).await?;
            sent.add(statement);
        }
        let keys: Vec<Vec<String>> = batch.iter().filter_map(|row| row.key_before.clone()).collect();
        let back = rows_by_key(session, kept, &keys, Lock::No).await?;
        let is_back = |row: &KeptRow| {
            let key = row.key_before.as_ref();
            key.and_then(|key| back.get(key)).map(Fingerprint::of) == row.before
        };
        ensure!(batch.iter().all(is_back), said!("A row did not come back as it was, so nothing was undone"));
    }
    for statement in &table.complete {
        session.execute(statement).await?;
        sent.add(statement.clone());
    }
    ensure!(sent.finish().digest == approved.digest, said!(CHANGED_MEANWHILE));
    let object = Object::Table { schema: kept.schema.clone(), name: kept.name.clone() };
    let record = keeping.object_record(Structure::FileTableAdded(object))?;
    keeping.finish_record(record, &[id.to_owned()])
}

pub(super) async fn check_name(session: &mut impl SqlSession, name: &str) -> Result<()> {
    if exists(session, name).await? {
        bail!(OtherShape(tr!("There is something else called %{name} now.", name)));
    }
    Ok(())
}

pub(super) async fn exists(session: &mut impl SqlSession, name: &str) -> Result<bool> {
    let name = name.replace('\'', "''");
    let question = format!("SELECT 1 FROM sqlite_schema WHERE lower(name) = lower('{name}')");
    Ok(!session.rows(&question).await?.is_empty())
}
