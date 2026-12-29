//! Keeps the old state of a change while it runs: the old rows are read and locked in the transaction that changes
//! them, and the record is on the disk before the commit.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context as _, Result, bail};

use super::{
    CannotBeKept, Loss, LossAccepted, Outlook, Proof,
    dropped::{DropStatement, Object, Renamed},
    effects::{self, Effect, Plan},
    file_table,
    record::{Header, KeptRow, KeptTable, Kind, RowCounts},
    statement::{DroppedColumn, Simple},
    store::{Entry, Reader, State, Store, TableName, Writer, now_in_milliseconds, size},
    structure::{self, Structure},
};
use crate::db::{
    Engine, Row, Table,
    edit::{self, Change, Dialect as _, SqlSession},
};

/// How much of the old rows is in memory at once.
const PAGE_BYTES: u64 = 2 * 1024 * 1024;
const PAGE_ROWS: u64 = 1_000;
/// A single row has to fit into memory a few times.
const MAX_ROW_BYTES: u64 = 4 * 1024 * 1024;
/// How many rows one question names by their keys.
pub(super) const KEYS_AT_ONCE: usize = 100;

/// What becomes of the old state of one approved change.
pub struct Keeping<'a> {
    way: KeepingWay<'a>,
    entry: Entry,
}

enum KeepingWay<'a> {
    Record(Store),
    Nothing(&'a LossAccepted),
}

/// The old state, read and locked. The change itself comes next.
pub struct Before {
    /// None when nothing is kept.
    held: Option<Held>,
}

struct Held {
    plan: Plan,
    writer: Writer,
    counts: RowCounts,
    /// The old state of rows that are still there afterwards.
    changing: Reader,
    /// How many rows the statement has to hit.
    own_rows: u64,
}

/// An old row that will be compared with the new one.
#[derive(serde::Serialize, serde::Deserialize)]
struct OldRow {
    table: usize,
    kind: Kind,
    /// Which of several changes it belongs to. Its key may be another one afterwards.
    change: Option<usize>,
    cells: Row,
}

impl<'a> Keeping<'a> {
    /// `entry` describes the change without values. Its state, counts and size are filled in here.
    pub fn new(store: Store, entry: Entry) -> Self {
        Self { way: KeepingWay::Record(store), entry: Entry { is_kept: true, state: State::Sent, ..entry } }
    }

    /// The change runs without a record.
    pub fn nothing(accepted: &'a LossAccepted, entry: Entry) -> Self {
        Self { way: KeepingWay::Nothing(accepted), entry }
    }

    fn store(&self) -> Option<&Store> {
        match &self.way {
            KeepingWay::Record(store) => Some(store),
            KeepingWay::Nothing(_) => None,
        }
    }

    /// The proof of a change that no record was begun for.
    fn without_record(&self) -> Result<Proof<'a>> {
        match &self.way {
            KeepingWay::Nothing(accepted) => Ok(Proof::LossAccepted(accepted)),
            KeepingWay::Record(_) => bail!(CannotBeKept::because(tr!("Its old state was not written down."))),
        }
    }

    fn header(&self, tables: Vec<KeptTable>) -> Header {
        let (connection_id, database) = (self.entry.connection_id.clone(), self.entry.database.clone());
        Header { connection_id, database, tables, structure: None }
    }

    pub fn keeps(&self) -> bool {
        self.store().is_some()
    }

    /// For changes to single rows, which the person made in the table.
    pub async fn before_changes(
        &self,
        session: &mut impl SqlSession,
        table: &Table,
        changes: &[Change],
    ) -> Result<Before> {
        let Some(store) = self.store() else { return Ok(Before { held: None }) };
        let plan = effects::of_changes(session, table, changes).await?;
        let mut copy = Copy::start(store, self, &plan)?;
        set_exact(session, true).await?;
        for effect in &plan.effects {
            copy.old_rows(session, &plan, effect).await?;
        }
        let kept = &plan.tables[plan.root].kept;
        let kind = plan.kind_of_own_updates();
        let mut updated: Vec<(usize, &[String])> = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            if let Change::Update { row, .. } = change {
                updated.push((index, &row.key));
            }
        }
        for group in updated.chunks(KEYS_AT_ONCE) {
            let keys: Vec<&[String]> = group.iter().map(|(_, key)| *key).collect();
            let rows = rows_now(session, kept, table, &keys).await?;
            for ((index, _), cells) in group.iter().zip(rows) {
                copy.changing.line(&OldRow { table: plan.root, kind, change: Some(*index), cells })?;
            }
        }
        set_exact(session, false).await?;
        Ok(Before { held: Some(copy.finish(plan)?) })
    }

    /// `keys` are the keys of the rows now, one per change, as `save_rows` knows them.
    pub async fn after_changes(
        &self,
        before: Before,
        session: &mut impl SqlSession,
        table: &Table,
        changes: &[Change],
        keys: &[Option<Vec<String>>],
    ) -> Result<Proof<'a>> {
        let Some(mut held) = before.held else { return self.without_record() };
        set_exact(session, true).await?;
        let root = held.plan.root;
        let kept = held.plan.tables[root].kept.clone();
        let mut added = Vec::new();
        for (change, key) in changes.iter().zip(keys) {
            if matches!(change, Change::Insert { .. }) {
                added.push(known_key(key)?);
            }
        }
        for group in added.chunks(KEYS_AT_ONCE) {
            for cells in rows_now(session, &kept, table, group).await? {
                held.keep(KeptRow::of_insertion(root, &kept, &cells))?;
            }
        }
        // The rows that the person changed, which may have another key now, and those that a cascade changed.
        let mut own = Vec::new();
        let mut waiting = Vec::new();
        while let Some(old) = held.changing.line::<OldRow>()? {
            let Some(index) = old.change else {
                waiting.push(old);
                if waiting.len() == KEYS_AT_ONCE {
                    held.compare(session, std::mem::take(&mut waiting)).await?;
                }
                continue;
            };
            own.push((old, known_key(&keys[index])?));
            if own.len() == KEYS_AT_ONCE {
                held.compare_own(session, table, std::mem::take(&mut own)).await?;
            }
        }
        held.compare_own(session, table, own).await?;
        held.compare(session, waiting).await?;
        self.finish(held, session).await
    }

    /// For one statement that changes or deletes the rows that a condition names.
    pub async fn before_statement(
        &self,
        session: &mut impl SqlSession,
        statement: &Simple,
    ) -> Result<Before> {
        let Some(store) = self.store() else { return Ok(Before { held: None }) };
        let plan = effects::of_statement(session, statement).await?;
        let mut copy = Copy::start(store, self, &plan)?;
        set_exact(session, true).await?;
        for effect in &plan.effects {
            copy.old_rows(session, &plan, effect).await?;
        }
        set_exact(session, false).await?;
        Ok(Before { held: Some(copy.finish(plan)?) })
    }

    pub async fn after_statement(
        &self,
        before: Before,
        session: &mut impl SqlSession,
        hit_rows: u64,
    ) -> Result<Proof<'a>> {
        let Some(mut held) = before.held else { return self.without_record() };
        // The locked rows still match, and no others can by now, so the same number means the same rows.
        if hit_rows != held.own_rows {
            bail!(CannotBeKept::because(tr!(
                "The statement hit %{hit_rows} rows, and Swale had kept %{own_rows}.",
                hit_rows,
                own_rows = held.own_rows
            )));
        }
        set_exact(session, true).await?;
        let mut waiting = Vec::new();
        while let Some(old) = held.changing.line::<OldRow>()? {
            waiting.push(old);
            if waiting.len() == KEYS_AT_ONCE {
                held.compare(session, std::mem::take(&mut waiting)).await?;
            }
        }
        held.compare(session, waiting).await?;
        self.finish(held, session).await
    }

    async fn finish(&self, held: Held, session: &mut impl SqlSession) -> Result<Proof<'a>> {
        set_exact(session, false).await?;
        let tables = held.plan.tables.iter();
        let tables = tables
            .map(|table| TableName { schema: table.kept.schema.clone(), name: table.kept.name.clone() });
        let entry = Entry {
            time: now_in_milliseconds(),
            tables: Some(tables.collect()),
            counts: held.counts,
            ..self.entry.clone()
        };
        Ok(Proof::Kept(held.writer.finish(entry)?))
    }

    /// For a change of a structure. `table` is as the change leaves it.
    pub(super) fn structure_record(
        &self,
        table: KeptTable,
        structure: Structure,
    ) -> Result<Option<OwnRecord>> {
        let name = TableName { schema: table.schema.clone(), name: table.name.clone() };
        self.begin_record(Header { structure: Some(structure), ..self.header(vec![table]) }, vec![name])
    }

    /// For a whole table or database, which has no rows here.
    pub(super) fn object_record(&self, structure: Structure) -> Result<Option<OwnRecord>> {
        let object = match &structure {
            Structure::Dropped(dropped) => &dropped.object,
            Structure::Added(object) | Structure::FileTableAdded(object) => object,
            _ => bail!(said!("This is not about a whole table or database")),
        };
        let names = match object {
            Object::Table { schema, name } => vec![TableName { schema: schema.clone(), name: name.clone() }],
            Object::Schema { .. } | Object::Database { .. } => Vec::new(),
        };
        self.begin_record(Header { structure: Some(structure), ..self.header(Vec::new()) }, names)
    }

    pub(super) fn id(&self) -> &str {
        &self.entry.id
    }

    /// Puts the change into the list before anything happens. `never_happened` takes it out again.
    pub(super) fn announce(&self, renamed: Renamed) -> Result<()> {
        let store = self.store().context(said!("Nothing is kept"))?;
        store.write_entry(&Entry { renamed: Some(renamed), ..self.entry.clone() })
    }

    /// For a change that knows its rows and writes them down itself. None when nothing is kept.
    pub(super) fn record_of(&self, tables: Vec<KeptTable>) -> Result<Option<OwnRecord>> {
        let names =
            tables.iter().map(|table| TableName { schema: table.schema.clone(), name: table.name.clone() });
        let names = names.collect();
        self.begin_record(self.header(tables), names)
    }

    fn begin_record(&self, header: Header, tables: Vec<TableName>) -> Result<Option<OwnRecord>> {
        let Some(store) = self.store() else { return Ok(None) };
        let mut writer = store.write(&self.entry.id)?;
        writer.line(&header)?;
        let renamed = header.structure.as_ref().and_then(Structure::renamed);
        Ok(Some(OwnRecord { writer, counts: RowCounts::default(), tables, renamed }))
    }

    pub(super) fn finish_record(&self, record: Option<OwnRecord>, undoes: &[String]) -> Result<Proof<'a>> {
        let Some(record) = record else { return self.without_record() };
        let entry = Entry {
            time: now_in_milliseconds(),
            tables: Some(record.tables),
            counts: record.counts,
            undoes: undoes.to_vec(),
            renamed: record.renamed,
            ..self.entry.clone()
        };
        Ok(Proof::Kept(record.writer.finish(entry)?))
    }

    /// Nothing of the record stays when the server refuses the commit. When nobody knows, it stays `Sent`.
    pub async fn commit(&self, session: &mut impl SqlSession, proof: &Proof<'_>) -> Result<()> {
        let committed = session.commit(proof).await;
        match &committed {
            Ok(()) => self.is_done(proof),
            Err(error) if error.to_string() == edit::OUTCOME_UNKNOWN => {}
            Err(_) => self.never_happened(),
        }
        committed
    }

    /// The commit went through. A listing that cannot be written now stays `Sent`, and the next start finds out.
    pub(super) fn is_done(&self, proof: &Proof<'_>) {
        if let (Some(store), Proof::Kept(kept)) = (self.store(), proof) {
            _ = store.set_state(kept.id(), State::Done);
        }
    }

    /// It was rolled back for sure.
    pub fn never_happened(&self) {
        if let Some(store) = self.store() {
            _ = store.delete(&self.entry.id);
        }
    }
}

pub(super) struct OwnRecord {
    writer: Writer,
    counts: RowCounts,
    tables: Vec<TableName>,
    renamed: Option<Renamed>,
}

impl OwnRecord {
    pub fn keep(&mut self, row: &KeptRow) -> Result<()> {
        self.counts.add(row.kind);
        self.writer.line(row)
    }

    pub fn line(&mut self, content: &impl serde::Serialize) -> Result<()> {
        self.writer.line(content)
    }

    /// For what a program writes.
    pub fn output(&mut self) -> &mut (dyn std::io::Write + Send) {
        &mut self.writer
    }
}

/// Reads old rows page by page and writes them away.
struct Copy {
    writer: Writer,
    /// Rows that stay, for the comparison after the change.
    changing: Writer,
    counts: RowCounts,
    own_rows: u64,
}

impl Copy {
    fn start(store: &Store, keeping: &Keeping, plan: &Plan) -> Result<Self> {
        let id = &keeping.entry.id;
        let mut writer = store.write(id)?;
        let tables = plan.tables.iter().map(|table| table.kept.clone()).collect();
        writer.line(&keeping.header(tables))?;
        // The number of this program stays at the end, so cleaning up leaves the file alone.
        let changing = store.write(&format!("changing-{id}"))?;
        Ok(Self { writer, changing, counts: RowCounts::default(), own_rows: 0 })
    }

    async fn old_rows(&mut self, session: &mut impl SqlSession, plan: &Plan, effect: &Effect) -> Result<()> {
        let kept = &plan.tables[effect.table].kept;
        let mut pages = Pages::start(session, kept, &effect.condition).await?;
        while let Some(rows) = pages.next(session).await? {
            for cells in rows {
                match effect.kind {
                    Kind::Deleted => {
                        self.writer.line(&KeptRow::of_deletion(effect.table, kept, cells))?;
                        self.counts.add(Kind::Deleted);
                    }
                    kind => self.changing.line(&OldRow { table: effect.table, kind, change: None, cells })?,
                }
            }
        }
        if effect.is_own {
            self.own_rows = pages.rows;
        }
        Ok(())
    }

    fn finish(self, plan: Plan) -> Result<Held> {
        Ok(Held {
            plan,
            writer: self.writer,
            counts: self.counts,
            changing: self.changing.read_back()?,
            own_rows: self.own_rows,
        })
    }
}

impl Held {
    fn keep(&mut self, row: KeptRow) -> Result<()> {
        self.counts.add(row.kind);
        self.writer.line(&row)
    }

    /// Reads the rows that the person changed again, by the keys that they have now.
    async fn compare_own(
        &mut self,
        session: &mut impl SqlSession,
        table: &Table,
        old_rows: Vec<(OldRow, &[String])>,
    ) -> Result<()> {
        let root = self.plan.root;
        let kept = self.plan.tables[root].kept.clone();
        let keys: Vec<&[String]> = old_rows.iter().map(|(_, key)| *key).collect();
        let now = rows_now(session, &kept, table, &keys).await?;
        for ((old, _), after) in old_rows.into_iter().zip(now) {
            if let Some(row) = KeptRow::of_update(root, old.kind, &kept, old.cells, &after) {
                self.keep(row)?;
            }
        }
        Ok(())
    }

    /// Reads these rows again by their keys and keeps what became different.
    async fn compare(&mut self, session: &mut impl SqlSession, old_rows: Vec<OldRow>) -> Result<()> {
        let mut by_table: BTreeMap<usize, Vec<OldRow>> = BTreeMap::new();
        for old in old_rows {
            by_table.entry(old.table).or_default().push(old);
        }
        for (table, old_rows) in by_table {
            let kept = self.plan.tables[table].kept.clone();
            let keys: Vec<Vec<String>> = old_rows.iter().filter_map(|old| kept.key_of(&old.cells)).collect();
            let mut now = rows_by_key(session, &kept, &keys, Lock::Rows).await?;
            for old in old_rows {
                let key = kept.key_of(&old.cells).unwrap_or_default();
                let Some(after) = now.remove(&key) else {
                    let reason = tr!("A row of %{kept} got another key or went away.", kept = kept.name);
                    bail!(CannotBeKept::because(reason));
                };
                if let Some(row) = KeptRow::of_update(table, old.kind, &kept, old.cells, &after) {
                    self.keep(row)?;
                }
            }
        }
        Ok(())
    }
}

/// The rows of a condition in the order of their key, locked, never more than a few megabytes at once.
pub(super) struct Pages<'a> {
    kept: &'a KeptTable,
    condition: &'a str,
    rows_at_once: u64,
    /// How many there are, and how many came so far.
    rows: u64,
    seen: u64,
    last_key: Option<Vec<String>>,
}

impl<'a> Pages<'a> {
    pub async fn start(
        session: &mut impl SqlSession,
        kept: &'a KeptTable,
        condition: &'a str,
    ) -> Result<Self> {
        let amount = amount(session, kept, condition).await?;
        let rows_at_once = (PAGE_BYTES / amount.largest.max(1)).clamp(1, PAGE_ROWS);
        Ok(Self { kept, condition, rows_at_once, rows: amount.rows, seen: 0, last_key: None })
    }

    pub async fn next(&mut self, session: &mut impl SqlSession) -> Result<Option<Vec<Row>>> {
        let statement = {
            let dialect = session.dialect();
            let after = match &self.last_key {
                Some(key) => format!(" AND ({})", effects::after_key(dialect, self.kept, key)?),
                None => String::new(),
            };
            format!(
                "{} WHERE ({}\n){after} ORDER BY {} LIMIT {}{}",
                effects::select_exact(dialect, self.kept),
                self.condition,
                effects::key_columns(dialect, self.kept),
                self.rows_at_once,
                dialect.hold_rows()
            )
        };
        let rows = session.rows(&statement).await?;
        self.seen += rows.len() as u64;
        let Some(last) = rows.last() else {
            if self.seen != self.rows {
                let reason = tr!("Somebody else is changing %{kept} at the moment.", kept = self.kept.name);
                bail!(CannotBeKept::because(reason));
            }
            return Ok(None);
        };
        self.last_key = Some(self.kept.key_of(last).context(said!("A key without a value"))?);
        Ok(Some(rows))
    }
}

pub(super) struct Amount {
    pub rows: u64,
    pub bytes: u64,
    /// The largest row.
    pub largest: u64,
}

/// Counts what a condition names. Fails when a row is too large to hold.
pub(super) async fn amount(
    session: &mut impl SqlSession,
    kept: &KeptTable,
    condition: &str,
) -> Result<Amount> {
    let statement = effects::measure(session.dialect(), kept, condition);
    let measured = session.rows(&statement).await?;
    let measured = measured.first().context(said!("The server did not count the rows"))?;
    // A sum may come as a decimal number.
    let number = |index: usize| -> Result<u64> {
        let text = measured.get(index).and_then(Option::as_deref).unwrap_or("0");
        let whole = text.split('.').next().unwrap_or_default();
        whole.parse().context(said!("The server did not count the rows"))
    };
    let amount = Amount { rows: number(0)?, bytes: number(1)?, largest: number(2)? };
    if amount.largest > MAX_ROW_BYTES {
        let largest = size(amount.largest);
        let reason =
            tr!("A row of %{kept} has %{largest}, more than Swale can keep.", kept = kept.name, largest);
        bail!(CannotBeKept::because(reason));
    }
    Ok(amount)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lock {
    No,
    Rows,
}

/// The rows with these keys, as they are now. A row that is gone is missing.
pub(super) async fn rows_by_key(
    session: &mut impl SqlSession,
    kept: &KeptTable,
    keys: &[Vec<String>],
    lock: Lock,
) -> Result<HashMap<Vec<String>, Row>> {
    let mut found = HashMap::new();
    // One after the other when they are large, because nobody measured them.
    let mut pending = keys;
    let mut at_once = 1;
    while !pending.is_empty() {
        let (now, later) = pending.split_at(at_once.min(pending.len()));
        pending = later;
        let statement = {
            let dialect = session.dialect();
            let conditions = now.iter().map(|key| effects::exact_key_condition(dialect, kept, key));
            let conditions = conditions.collect::<Result<Vec<_>>>()?.join(" OR ");
            let lock = if lock == Lock::Rows { dialect.hold_rows() } else { "" };
            format!("{} WHERE {conditions}{lock}", effects::select_exact(dialect, kept))
        };
        let rows = session.rows(&statement).await?;
        let bytes: usize = rows.iter().flatten().flatten().map(String::len).sum();
        at_once = if bytes as u64 > PAGE_BYTES / 4 { 1 } else { (at_once * 4).min(KEYS_AT_ONCE) };
        for row in rows {
            found.insert(kept.key_of(&row).context(said!("A key without a value"))?, row);
        }
    }
    Ok(found)
}

fn known_key(key: &Option<Vec<String>>) -> Result<&[String]> {
    let reason = tr!("The server does not say which key the new row got.");
    key.as_deref().ok_or_else(|| CannotBeKept::because(reason).into())
}

/// The rows with these keys of the table on the screen, in the same order. Asks for all of them at once, because the
/// rows are locked meanwhile and the server may be far away.
async fn rows_now(
    session: &mut impl SqlSession,
    kept: &KeptTable,
    table: &Table,
    keys: &[&[String]],
) -> Result<Vec<Row>> {
    let conditions = keys.iter().map(|key| edit::key_condition(session.dialect(), table, key));
    let conditions: Vec<String> = conditions.collect::<Result<_>>()?;
    let mut found: HashMap<Vec<String>, Row> = HashMap::new();
    if keys.len() > 1 {
        let any =
            conditions.iter().map(|condition| format!("({condition})")).collect::<Vec<_>>().join(" OR ");
        if amount(session, kept, &any).await?.bytes <= PAGE_BYTES {
            let statement = format!("{} WHERE {any}", effects::select_exact(session.dialect(), kept));
            for row in session.rows(&statement).await? {
                if let Some(key) = key_on_screen(kept, table, &row) {
                    found.insert(key, row);
                }
            }
        }
    }
    let mut rows = Vec::with_capacity(keys.len());
    for (key, condition) in keys.iter().zip(&conditions) {
        rows.push(match found.remove(*key) {
            Some(row) => row,
            // They are large, or the screen writes this key in another way than the record does.
            None => one_row(session, kept, condition).await?,
        });
    }
    Ok(rows)
}

/// The key of a row in the order that the table on the screen has for its columns.
fn key_on_screen(kept: &KeptTable, table: &Table, row: &Row) -> Option<Vec<String>> {
    let value_of = |name: &str| {
        let index = kept.columns.iter().position(|column| column.name == name)?;
        row.get(index)?.clone()
    };
    table.key.iter().map(|column| value_of(&column.name)).collect()
}

async fn one_row(session: &mut impl SqlSession, kept: &KeptTable, condition: &str) -> Result<Row> {
    amount(session, kept, condition).await?;
    let statement = format!("{} WHERE {condition}", effects::select_exact(session.dialect(), kept));
    let mut rows = session.rows(&statement).await?;
    match (rows.pop(), rows.is_empty()) {
        (Some(row), true) => Ok(row),
        _ => bail!(CannotBeKept::because(tr!("A row of %{kept} cannot be found again.", kept = kept.name))),
    }
}

/// How the server writes values must not depend on the settings of the person, and the person's own statement must
/// not notice.
pub(super) async fn set_exact(session: &mut impl SqlSession, is_on: bool) -> Result<()> {
    let settings = session.dialect().exact_settings();
    if let Some(settings) = settings {
        session.rows(if is_on { settings.set } else { settings.put_back }).await?;
    }
    Ok(())
}

/// What the review can promise. Only reads.
pub async fn outlook(session: &mut impl SqlSession, store: &Store, wanted: Wanted<'_>) -> Result<Outlook> {
    session.begin_reading().await?;
    let looked = look(session, store, wanted).await;
    _ = session.rollback().await;
    looked
}

#[derive(Clone, Copy)]
pub enum Wanted<'a> {
    Changes(&'a Table, &'a [Change]),
    Statement(&'a Simple),
    Column(&'a DroppedColumn),
    /// A table of an SQLite file, as it is written.
    FileTable(&'a str),
}

async fn look(session: &mut impl SqlSession, store: &Store, wanted: Wanted<'_>) -> Result<Outlook> {
    let plan = match wanted {
        Wanted::Changes(table, changes) => effects::of_changes(session, table, changes).await?,
        Wanted::Statement(statement) => effects::of_statement(session, statement).await?,
        Wanted::FileTable(written) => return file_table::outlook(session, store, written).await,
        Wanted::Column(dropped) => return structure::outlook(session, store, dropped).await,
    };
    let mut bytes = 0;
    let mut lost = Vec::new();
    for effect in &plan.effects {
        let kept = &plan.tables[effect.table].kept;
        let amount = amount(session, kept, &effect.condition).await?;
        bytes += amount.bytes;
        if amount.rows > 0 {
            let count = amount.rows;
            let table = format!("{}.{}", kept.schema, kept.name);
            lost.push(match effect.kind {
                Kind::Deleted => {
                    counted!(count, "%{count} row of %{table}", "%{count} rows of %{table}", count, table)
                }
                _ => counted!(
                    count,
                    "%{count} old value in %{table}",
                    "%{count} old values in %{table}",
                    count,
                    table
                ),
            });
        }
        if effect.kind == Kind::Deleted {
            plan.refuse_long_chains(effect, amount.rows)?;
        }
    }
    // Compressed it is smaller, by how much nobody knows before. The writer counts again.
    let room = store.room()?;
    if bytes / 4 > room {
        let reason = tr!(
            "The old state is %{bytes}, and there is room for %{room}.",
            bytes = size(bytes),
            room = size(room)
        );
        return Ok(Outlook::CannotBeUndone(Loss { reason, lost, needs_room: true }));
    }
    Ok(Outlook::kept(plan.notes()))
}

/// Runs one simple statement and keeps what it changes. All or nothing. Returns how many rows it hit, or None when it
/// was not about rows.
pub async fn run_statement(
    session: &mut impl SqlSession,
    statement: &str,
    expected_rows: Option<u64>,
    keeping: Keeping<'_>,
) -> Result<Option<u64>> {
    let engine = session.dialect().engine();
    if let Some(dropped) = DroppedColumn::read(engine, statement) {
        session.begin().await?;
        let kept = structure::drop_column(session, statement, &dropped, &keeping, &[]).await;
        end(session, &keeping, kept.map(|proof| ((), proof))).await?;
        return Ok(None);
    }
    if let (Engine::Sqlite, Some(DropStatement::Table(written))) =
        (engine, DropStatement::read(engine, statement))
    {
        session.begin().await?;
        let kept = file_table::drop_table(session, statement, &written, &keeping, &[]).await;
        end(session, &keeping, kept.map(|proof| ((), proof))).await?;
        return Ok(None);
    }
    let simple = Simple::read(engine, statement)?;
    if simple.is_truncate && engine == Engine::MySql {
        return truncate_for_good(session, statement, &simple, expected_rows, &keeping).await.map(Some);
    }
    begin_with_fixed_rows(session, engine).await?;
    let ran = run_inside(session, statement, &simple, expected_rows, &keeping).await;
    end(session, &keeping, ran).await.map(Some)
}

/// Commits what has its proof, and takes everything else back.
pub(super) async fn end<T>(
    session: &mut impl SqlSession,
    keeping: &Keeping<'_>,
    ran: Result<(T, Proof<'_>)>,
) -> Result<T> {
    match ran {
        Ok((result, proof)) => {
            keeping.commit(session, &proof).await?;
            Ok(result)
        }
        Err(error) => {
            // A connection that broke takes its transaction with it.
            _ = session.rollback().await;
            keeping.never_happened();
            Err(error)
        }
    }
}

/// A trigger can make the statement skip a row that was kept. If a new row could begin to match in its place, the
/// numbers would still be equal, so no new row may appear between the copy and the statement. PostgreSQL then works on
/// one snapshot, and MySQL locks the gaps between the rows.
async fn begin_with_fixed_rows(session: &mut impl SqlSession, engine: Engine) -> Result<()> {
    const FIXED_ROWS: &str = "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ";
    if engine == Engine::MySql {
        // For the next transaction, and refused inside of one.
        session.execute(FIXED_ROWS).await?;
    }
    session.begin().await?;
    if engine == Engine::Postgres
        && let Err(error) = session.execute(FIXED_ROWS).await
    {
        _ = session.rollback().await;
        return Err(error);
    }
    Ok(())
}

/// MySQL commits a TRUNCATE by itself and cannot take it back, so the record is complete before it is sent. Nobody
/// else can reach the table in between.
async fn truncate_for_good<'a>(
    session: &mut impl SqlSession,
    statement: &str,
    simple: &Simple,
    expected_rows: Option<u64>,
    keeping: &Keeping<'a>,
) -> Result<u64> {
    let table = &simple.written_table;
    // Every name that a query uses needs its own lock.
    session.execute(&format!("LOCK TABLES {table} WRITE, {table} AS t WRITE")).await?;
    let (rows, proof) = match copy_all(session, simple, expected_rows, keeping).await {
        Ok(copied) => copied,
        Err(error) => {
            _ = session.execute("UNLOCK TABLES").await;
            keeping.never_happened();
            return Err(error);
        }
    };
    let emptied = session.execute(statement).await;
    let is_still_connected = session.execute("UNLOCK TABLES").await.is_ok();
    match emptied {
        Ok(_) => keeping.is_done(&proof),
        // The server refused it. When the connection broke instead, the next look at the table tells.
        Err(_) if is_still_connected => keeping.never_happened(),
        Err(_) => {}
    }
    emptied.map(|_| rows)
}

async fn copy_all<'a>(
    session: &mut impl SqlSession,
    simple: &Simple,
    expected_rows: Option<u64>,
    keeping: &Keeping<'a>,
) -> Result<(u64, Proof<'a>)> {
    let before = keeping.before_statement(session, simple).await?;
    let rows = before.held.as_ref().map_or(0, |held| held.own_rows);
    if let Some(expected) = expected_rows
        && rows != expected
    {
        bail!(edit::other_row_count(expected, Some(rows), true));
    }
    Ok((rows, keeping.after_statement(before, session, rows).await?))
}

async fn run_inside<'a>(
    session: &mut impl SqlSession,
    statement: &str,
    simple: &Simple,
    expected_rows: Option<u64>,
    keeping: &Keeping<'a>,
) -> Result<(u64, Proof<'a>)> {
    if simple.is_truncate {
        // Locks on the rows would not stop new ones between the copy and the end of them.
        session.execute(&format!("LOCK TABLE {} IN ACCESS EXCLUSIVE MODE", simple.written_table)).await?;
    }
    let before = keeping.before_statement(session, simple).await?;
    let mut hit_rows = session.execute(statement).await?;
    if let (true, Some(held)) = (simple.is_truncate, &before.held) {
        hit_rows = held.own_rows;
    }
    if let Some(expected) = expected_rows
        && hit_rows != expected
    {
        bail!(edit::other_row_count(expected, Some(hit_rows), true));
    }
    let proof = keeping.after_statement(before, session, hit_rows).await?;
    Ok((hit_rows, proof))
}
