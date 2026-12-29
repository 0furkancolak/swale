//! Takes changes back: first it compares every row with the fingerprint that the change left behind, then it writes the
//! old values, in the same transaction. What somebody else wrote since is never touched.

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, bail};

use super::{
    CannotBeKept, Proof,
    dropped::{self, Object, Tools},
    effects::{self, MAX_CHAINED_ROWS},
    facts::{self, TableFacts},
    keeping::{KEYS_AT_ONCE, Keeping, Lock, end, rows_by_key, set_exact},
    record::{Fingerprint, Header, KeptRow, KeptTable, Kind},
    store::{Entry, Reader, State, Store},
    structure::{self, Structure},
};
use crate::{
    db::{
        Engine, Row,
        edit::{Dialect, SqlSession},
    },
    guard::{More, StatementDigest},
};

/// One statement does not get longer than about this.
pub(super) const STATEMENT_BYTES: usize = 1024 * 1024;
/// How many statements the review holds. The digest covers the others.
const SHOWN_BYTES: usize = 256 * 1024;
/// Changes on top of each other are put together in memory.
const MAX_COMBINED_ROWS: usize = 20_000;
const MAX_COMBINED_BYTES: usize = 8 * 1024 * 1024;
/// A change of this run may still be on its way to the server.
const ON_ITS_WAY: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// What can become of a change now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing changed since.
    Whole,
    /// Swale changed the same rows again. These go back too, newest first, all or nothing.
    Together(Vec<String>),
    /// Somebody else changed some rows since. The others can go back.
    Part { changed: u64, left: u64 },
    /// A deleted database can come back, but another one has its name by now.
    NameTaken(String),
    /// Holds the reason, as a whole sentence.
    No(String),
}

/// How to go back, checked against the server a moment ago. Going back checks again.
pub struct Way {
    source: Source,
    tables: Vec<KeptTable>,
    /// The changes that are taken back, newest first.
    pub ids: Vec<String>,
    pub rows: u64,
    /// Where the changes were made, out of their records.
    pub connection_id: String,
    pub database: String,
    /// These rows refer to rows that go away, so they are put back before that.
    first: HashSet<TouchedRow>,
    /// The places of the tables, each after those it refers to.
    order: Vec<usize>,
    /// For a database whose own name is taken.
    new_name: Option<String>,
}

impl Way {
    /// Whether the programs of the engine are needed for it.
    pub fn needs_tools(&self) -> bool {
        matches!(&self.source, Source::Structure { structure, .. } if structure.needs_tools())
    }
}

impl Way {
    /// The name of the table when there is only one.
    pub fn only_table(&self) -> Option<&str> {
        match self.tables.as_slice() {
            [only] => Some(&only.name),
            _ => None,
        }
    }
}

/// The statements of a way, as many as fit into a review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub shown: Vec<String>,
    pub total: u64,
    /// Over all of them.
    pub digest: [u8; 32],
}

impl Preview {
    /// What the review says about the statements that it does not show.
    pub fn more(&self) -> Option<More> {
        let statements = self.total - self.shown.len() as u64;
        (statements > 0).then_some(More { statements, digest: self.digest })
    }
}

enum Source {
    /// The rows of one record without these, counted from zero.
    Record {
        store: Store,
        id: String,
        without: HashSet<u64>,
    },
    Combined(Vec<KeptRow>),
    /// The structure of the only table goes back.
    Structure {
        store: Store,
        id: String,
        structure: Structure,
    },
}

/// Only reads. `new_name` is for a database whose own name is taken.
pub async fn look(
    session: &mut impl SqlSession,
    store: &Store,
    id: &str,
    new_name: Option<&str>,
) -> Result<(Verdict, Option<Way>)> {
    session.begin_reading().await?;
    let looked = look_inside(session, store, id, new_name).await;
    _ = session.rollback().await;
    looked
}

async fn look_inside(
    session: &mut impl SqlSession,
    store: &Store,
    id: &str,
    new_name: Option<&str>,
) -> Result<(Verdict, Option<Way>)> {
    let no = |reason: String| Ok((Verdict::No(reason), None));
    let entry = store.entry(id)?;
    if !entry.is_kept {
        return no(tr!("This change was made without a record."));
    }
    if entry.state != State::Done {
        return no(tr!("This change was taken back already, or it is not known whether it happened."));
    }
    set_exact(session, true).await?;
    let mut header =
        store.read(id)?.line::<Header>()?.context(said!("The record of this change is empty"))?;
    if (&header.connection_id, &header.database) != (&entry.connection_id, &entry.database) {
        return no(tr!("The record of this change belongs to another database."));
    }
    if let Some(structure) = header.structure.clone() {
        let database = match &mut header.structure {
            Some(Structure::Dropped(dropped)) => match &mut dropped.object {
                Object::Database { name } => Some(name),
                Object::Table { .. } | Object::Schema { .. } => None,
            },
            _ => None,
        };
        let mut wanted_name = None;
        if let Some(name) = database {
            if let Some(new_name) = new_name {
                new_name.clone_into(name);
            }
            wanted_name = Some(name.clone());
        }
        if let Some(reason) = structure::is_as_left(session, &header).await? {
            return match wanted_name {
                Some(name) => Ok((Verdict::NameTaken(name), None)),
                None => no(reason),
            };
        }
        let new_name = new_name.filter(|_| wanted_name.is_some()).map(str::to_owned);
        let way = Way {
            source: Source::Structure { store: store.clone(), id: id.into(), structure },
            tables: header.tables,
            ids: vec![id.into()],
            rows: 0,
            first: HashSet::new(),
            order: Vec::new(),
            new_name,
            connection_id: entry.connection_id,
            database: entry.database,
        };
        return Ok((Verdict::Whole, Some(way)));
    }
    let tables = header.tables;
    let facts = match same_tables(session, &tables).await {
        Ok(facts) => facts,
        Err(error) => match error.downcast::<OtherShape>() {
            Ok(OtherShape(reason)) => return no(reason),
            Err(error) => return Err(error),
        },
    };

    let order = parents_first(&facts);
    let mut found = Differences::default();
    let mut rows = Rows::of_record(store, id, HashSet::new())?;
    let mut place = 0;
    loop {
        let batch = rows.take(KEYS_AT_ONCE)?;
        if batch.is_empty() {
            break;
        }
        let places: Vec<u64> = (place..).take(batch.len()).collect();
        place += batch.len() as u64;
        compare(session, &facts, batch.into_iter().zip(places).collect(), &mut found).await?;
    }
    let total = place;
    let first = found.settle_referrals(&tables, Rows::of_record(store, id, HashSet::new())?)?;
    if found.count == 0 {
        let source = Source::Record { store: store.clone(), id: id.into(), without: HashSet::new() };
        return Ok((
            Verdict::Whole,
            Some(Way {
                source,
                tables,
                ids: vec![id.into()],
                rows: total,
                first,
                order,
                new_name: None,
                connection_id: entry.connection_id.clone(),
                database: entry.database.clone(),
            }),
        ));
    }

    let later: Vec<Entry> = store
        .entries()?
        .into_iter()
        .filter(|later| {
            later.id > entry.id
                && later.connection_id == entry.connection_id
                && later.database == entry.database
                && later.state == State::Done
        })
        .collect();
    let on_top = depending(store, &later, &tables, found.touched)?;
    if !on_top.is_empty() {
        return look_together(session, store, &entry, on_top, facts).await;
    }
    let left = total - found.count;
    if left > 0 && !found.is_incomplete {
        let source = Source::Record { store: store.clone(), id: id.into(), without: found.places };
        let way = Way {
            source,
            tables,
            ids: vec![id.into()],
            rows: left,
            first,
            order,
            new_name: None,
            connection_id: entry.connection_id.clone(),
            database: entry.database.clone(),
        };
        return Ok((Verdict::Part { changed: found.count, left }, Some(way)));
    }
    let names: Vec<&str> = tables.iter().map(|table| table.name.as_str()).collect();
    let has_later_without_record = later.iter().any(|later| {
        let touches = |table: &super::store::TableName| names.contains(&table.name.as_str());
        !later.is_kept && later.tables.as_ref().is_none_or(|tables| tables.iter().any(touches))
    });
    no(if has_later_without_record {
        tr!("A later change to these rows was made without a record.")
    } else if found.is_incomplete {
        tr!("Somebody else changed too many of these rows since.")
    } else {
        tr!("Somebody else changed all of these rows since.")
    })
}

/// Combines changes on top of each other into one step per row and compares that with the server.
async fn look_together(
    session: &mut impl SqlSession,
    store: &Store,
    entry: &Entry,
    on_top: Vec<String>,
    facts: Vec<TableFacts>,
) -> Result<(Verdict, Option<Way>)> {
    let no = |reason: &str| Ok((Verdict::No(reason.to_owned()), None));
    let mut facts = facts;
    let mut ids = on_top;
    ids.sort_unstable_by(|one, other| other.cmp(one));
    let later = ids.clone();
    ids.push(entry.id.clone());

    let mut combined = Combined::default();
    for id in &ids {
        let mut reader = store.read(id)?;
        let header = reader.line::<Header>()?.context(said!("The record of this change is empty"))?;
        if (&header.connection_id, &header.database) != (&entry.connection_id, &entry.database) {
            return no(&tr!("The record of a later change belongs to another database."));
        }
        let mut places = Vec::new();
        for table in header.tables {
            let known = facts
                .iter()
                .position(|known| known.kept.schema == table.schema && known.kept.name == table.name);
            places.push(match known {
                Some(place) if facts[place].kept == table => place,
                Some(_) => return no(&tr!("One of these tables was changed since.")),
                None => {
                    let read = same_tables(session, std::slice::from_ref(&table)).await;
                    let Ok(read) = read else { return no(&tr!("One of these tables was changed since.")) };
                    facts.extend(read);
                    facts.len() - 1
                }
            });
        }
        while let Some(mut row) = reader.line::<KeptRow>()? {
            row.table = places[row.table];
            if !combined.add(row)? {
                return no(&tr!("Somebody else changed some of these rows in between."));
            }
        }
    }
    let (facts, rows) = combined.finish(facts);
    let tables: Vec<KeptTable> = facts.iter().map(|table| table.kept.clone()).collect();
    let order = parents_first(&facts);
    let mut found = Differences::default();
    let mut places = 0..;
    for batch in rows.chunks(KEYS_AT_ONCE) {
        let batch = batch.iter().cloned().zip(&mut places).collect();
        compare(session, &facts, batch, &mut found).await?;
    }
    let first = found.settle_referrals(&tables, Rows::Combined(rows.clone().into_iter()))?;
    if found.count > 0 {
        return no(&tr!("Swale changed these rows again later, and somebody else changed some of them too."));
    }
    let count = rows.len() as u64;
    let way = Way {
        source: Source::Combined(rows),
        tables,
        ids,
        rows: count,
        first,
        order,
        new_name: None,
        connection_id: entry.connection_id.clone(),
        database: entry.database.clone(),
    };
    Ok((Verdict::Together(later), Some(way)))
}

/// A table is not as it was, with the reason.
#[derive(Debug)]
pub(super) struct OtherShape(pub String);

impl std::fmt::Display for OtherShape {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for OtherShape {}

pub(super) async fn same_tables(
    session: &mut impl SqlSession,
    tables: &[KeptTable],
) -> Result<Vec<TableFacts>> {
    let mut found = Vec::new();
    for table in tables {
        let now = match facts::read(session, &table.schema, &table.name).await {
            Ok(now) => now,
            Err(error) => match error.downcast::<CannotBeKept>() {
                Ok(CannotBeKept(loss)) => bail!(OtherShape(loss.reason)),
                Err(error) => return Err(error),
            },
        };
        if now.kept != *table {
            bail!(OtherShape(tr!("%{table} has other columns or another key now.", table = table.name)));
        }
        found.push(now);
    }
    Ok(found)
}

/// Schema, table and key of a row.
type TouchedRow = (String, String, Vec<String>);

fn touched(table: &KeptTable, key: Vec<String>) -> TouchedRow {
    (table.schema.clone(), table.name.clone(), key)
}

/// Rows that are not as the change left them.
#[derive(Default)]
struct Differences {
    count: u64,
    /// Which lines of the record.
    places: HashSet<u64>,
    /// The rows themselves, and others that refer to them.
    touched: HashSet<TouchedRow>,
    /// New rows that others refer to by now. Fine when all of those go back in the same step.
    referrals: Vec<Referral>,
    /// How many rows all of those have.
    referring: usize,
    /// There were too many to remember them all.
    is_incomplete: bool,
}

struct Referral {
    place: u64,
    row: TouchedRow,
    others: Vec<TouchedRow>,
}

impl Differences {
    /// Counts the new rows that cannot go away because of others. `rows` are all that go back in one step.
    /// Returns the rows that stay but have to let go of a new row first.
    fn settle_referrals(&mut self, tables: &[KeptTable], mut rows: Rows) -> Result<HashSet<TouchedRow>> {
        let mut referrals = std::mem::take(&mut self.referrals);
        let mut letting_go = HashMap::new();
        if !referrals.is_empty() {
            let others: HashSet<&TouchedRow> =
                referrals.iter().flat_map(|referral| &referral.others).collect();
            let mut place = 0;
            while let Some(row) = rows.next()? {
                let own = row.present_key().map(|key| touched(&tables[row.table], key.clone()));
                if let Some(own) = own.filter(|own| others.contains(own)) {
                    letting_go.insert(own, (place, row.kind));
                }
                place += 1;
            }
        }
        // A new row that has to stay keeps the ones that it refers to itself.
        loop {
            let goes_back = |other: &TouchedRow| {
                letting_go.get(other).is_some_and(|(place, _)| !self.places.contains(place))
            };
            let (possible, stuck): (Vec<_>, Vec<_>) =
                referrals.into_iter().partition(|referral| referral.others.iter().all(goes_back));
            referrals = possible;
            if stuck.is_empty() || self.is_incomplete {
                break;
            }
            for referral in stuck {
                self.add(referral.place, referral.others.into_iter().chain([referral.row]));
            }
        }
        let staying = letting_go.into_iter().filter(|(_, (place, kind))| {
            matches!(kind, Kind::Updated | Kind::AlsoUpdated) && !self.places.contains(place)
        });
        Ok(staying.map(|(row, _)| row).collect())
    }

    fn add(&mut self, place: u64, rows: impl IntoIterator<Item = TouchedRow>) {
        self.count += 1;
        if self.places.len() >= MAX_COMBINED_ROWS {
            self.is_incomplete = true;
            return;
        }
        self.places.insert(place);
        self.touched.extend(rows);
    }
}

async fn compare(
    session: &mut impl SqlSession,
    facts: &[TableFacts],
    batch: Vec<(KeptRow, u64)>,
    found: &mut Differences,
) -> Result<()> {
    let mut by_table: HashMap<usize, Vec<(KeptRow, u64)>> = HashMap::new();
    for (row, place) in batch {
        by_table.entry(row.table).or_default().push((row, place));
    }
    for (table, rows) in by_table {
        let table = &facts[table];
        let keys: Vec<Vec<String>> = rows.iter().filter_map(|(row, _)| row.present_key().cloned()).collect();
        let now = rows_by_key(session, &table.kept, &keys, Lock::No).await?;
        for (row, place) in rows {
            let key = row.present_key().context(said!("A row of the record has no key"))?.clone();
            let own = touched(&table.kept, key.clone());
            if now.get(&key).map(Fingerprint::of) != row.after {
                found.add(place, [own]);
                continue;
            }
            if row.kind == Kind::Inserted {
                let others = referring_rows(session, table, &key).await?;
                if others.is_empty() {
                    continue;
                }
                found.referring += others.len();
                if found.referring > MAX_COMBINED_ROWS {
                    found.add(place, others.into_iter().chain([own]));
                    found.is_incomplete = true;
                } else {
                    found.referrals.push(Referral { place, row: own, others });
                }
            }
        }
    }
    Ok(())
}

/// Rows of any table that refer to this one, at most a hundred per table.
async fn referring_rows(
    session: &mut impl SqlSession,
    table: &TableFacts,
    key: &[String],
) -> Result<Vec<TouchedRow>> {
    let mut found = Vec::new();
    for reference in &table.referenced_by {
        let child = facts::read(session, &reference.schema, &reference.table).await;
        let statement = {
            let dialect = session.dialect();
            let parent = effects::exact_key_condition(dialect, &table.kept, key)?;
            let refers = effects::refers_to(dialect, &table.kept, reference, &parent);
            match &child {
                Ok(child) => format!(
                    "{} WHERE {refers} LIMIT {KEYS_AT_ONCE}",
                    effects::select_exact(dialect, &child.kept)
                ),
                // Its rows have no names, but one of them is enough to stop.
                Err(_) => format!(
                    "SELECT 1 FROM {}.{} AS t WHERE {refers} LIMIT 1",
                    dialect.identifier(&reference.schema),
                    dialect.identifier(&reference.table)
                ),
            }
        };
        for row in session.rows(&statement).await? {
            found.push(match &child {
                Ok(child) => touched(&child.kept, child.kept.key_of(&row).unwrap_or_default()),
                Err(_) => (reference.schema.clone(), reference.table.clone(), Vec::new()),
            });
        }
    }
    // A row may refer to itself.
    let own = touched(&table.kept, key.to_vec());
    found.retain(|row| *row != own);
    Ok(found)
}

/// Which later changes touched one of these rows, or a row that one of those touched.
fn depending(
    store: &Store,
    later: &[Entry],
    tables: &[KeptTable],
    mut rows: HashSet<TouchedRow>,
) -> Result<Vec<String>> {
    let mut found = Vec::new();
    // Oldest first, because each one can lead to the next.
    for entry in later.iter().rev().filter(|entry| entry.is_kept) {
        let names = entry.tables.as_deref().unwrap_or_default();
        let may_touch = names.iter().any(|name| {
            tables.iter().any(|table| table.schema == name.schema && table.name == name.name)
                || rows.iter().any(|(schema, table, _)| *schema == name.schema && *table == name.name)
        });
        if !may_touch {
            continue;
        }
        let mut reader = store.read(&entry.id)?;
        let header = reader.line::<Header>()?.context(said!("The record of this change is empty"))?;
        if header.structure.is_some() {
            // Its lines are no rows. The table looks as before, so somebody took it back by other means.
            continue;
        }
        let mut own = Vec::new();
        let mut touches = false;
        while let Some(row) = reader.line::<KeptRow>()? {
            for key in [row.key_before, row.key_after].into_iter().flatten() {
                let row = touched(&header.tables[row.table], key);
                touches |= rows.contains(&row);
                if own.len() < MAX_COMBINED_ROWS {
                    own.push(row);
                }
            }
        }
        if touches {
            rows.extend(own);
            found.push(entry.id.clone());
        }
    }
    Ok(found)
}

/// One step per row out of several changes, given from the newest to the oldest.
#[derive(Default)]
struct Combined {
    /// By the key that the row has at the time that was reached.
    rows: HashMap<(usize, Vec<String>), KeptRow>,
    bytes: usize,
}

impl Combined {
    /// False when somebody else changed the row between two of the changes.
    fn add(&mut self, older: KeptRow) -> Result<bool> {
        let key = older.present_key().context(said!("A row of the record has no key"))?.clone();
        self.bytes +=
            older.old.iter().filter_map(|(_, value)| value.as_ref()).map(String::len).sum::<usize>();
        if self.rows.len() >= MAX_COMBINED_ROWS || self.bytes > MAX_COMBINED_BYTES {
            bail!(said!("These changes on top of each other are too large to take back in one step"));
        }
        let combined = match self.rows.remove(&(older.table, key)) {
            Some(newer) if newer.before != older.after => return Ok(false),
            Some(newer) => newer.on_top_of(older),
            None => older,
        };
        // Where the row is before the older change. One that was not there yet keeps its place under its later key.
        let key = combined.key_before.clone().or(combined.key_after.clone());
        if let Some(key) = key {
            self.rows.insert((combined.table, key), combined);
        }
        Ok(true)
    }

    /// The rows, and the tables with parents first.
    fn finish(self, facts: Vec<TableFacts>) -> (Vec<TableFacts>, Vec<KeptRow>) {
        let order = parents_first(&facts);
        let mut rows: Vec<KeptRow> = self.rows.into_values().filter(|row| row.before != row.after).collect();
        for row in &mut rows {
            row.table = order.iter().position(|place| *place == row.table).unwrap_or(row.table);
        }
        rows.sort_by(|one, other| {
            (one.table, &one.key_before, &one.key_after).cmp(&(
                other.table,
                &other.key_before,
                &other.key_after,
            ))
        });
        let mut facts: Vec<Option<TableFacts>> = facts.into_iter().map(Some).collect();
        let facts = order.iter().filter_map(|place| facts[*place].take()).collect();
        (facts, rows)
    }
}

/// The places of the tables, so that each comes after those it refers to. Tables in a circle come last.
fn parents_first(facts: &[TableFacts]) -> Vec<usize> {
    let mut order: Vec<usize> = Vec::new();
    while order.len() < facts.len() {
        let waiting = || (0..facts.len()).filter(|place| !order.contains(place));
        let refers_to_waiting = |child: usize| {
            waiting().filter(|parent| *parent != child).any(|parent| {
                facts[parent].referenced_by.iter().any(|reference| {
                    reference.schema == facts[child].kept.schema && reference.table == facts[child].kept.name
                })
            })
        };
        let next = waiting().find(|place| !refers_to_waiting(*place)).or_else(|| waiting().next());
        let Some(next) = next else { break };
        order.push(next);
    }
    order
}

impl KeptRow {
    /// Where the row is now: under its new key, or missing from its old one.
    fn present_key(&self) -> Option<&Vec<String>> {
        self.key_after.as_ref().or(self.key_before.as_ref())
    }

    /// Both changes as one. This one is the newer.
    fn on_top_of(self, older: Self) -> Self {
        let kind = match (older.before.is_some(), self.after.is_some()) {
            (false, _) => Kind::Inserted,
            (true, false) => Kind::Deleted,
            (true, true) => self.kind.max(older.kind).max(Kind::Updated),
        };
        let kind = if kind == Kind::Deleted && self.after.is_some() { Kind::Updated } else { kind };
        let mut old: std::collections::BTreeMap<usize, Option<String>> = self.old.into_iter().collect();
        old.extend(older.old);
        if kind == Kind::Inserted {
            old.clear();
        }
        Self {
            table: self.table,
            kind,
            key_before: older.key_before,
            key_after: self.key_after,
            old: old.into_iter().collect(),
            before: older.before,
            after: self.after,
        }
    }
}

/// The rows of a source one after the other.
enum Rows {
    Record { reader: Reader, next_place: u64, without: HashSet<u64> },
    Combined(std::vec::IntoIter<KeptRow>),
}

impl Rows {
    fn of_record(store: &Store, id: &str, without: HashSet<u64>) -> Result<Self> {
        let mut reader = store.read(id)?;
        reader.line::<Header>()?.context(said!("The record of this change is empty"))?;
        Ok(Self::Record { reader, next_place: 0, without })
    }

    fn of(source: &Source) -> Result<Self> {
        match source {
            Source::Record { store, id, without } => Self::of_record(store, id, without.clone()),
            Source::Combined(rows) => Ok(Self::Combined(rows.clone().into_iter())),
            Source::Structure { .. } => bail!(said!("This change is not about rows")),
        }
    }

    fn next(&mut self) -> Result<Option<KeptRow>> {
        match self {
            Self::Combined(rows) => Ok(rows.next()),
            Self::Record { reader, next_place, without } => loop {
                let Some(row) = reader.line::<KeptRow>()? else { return Ok(None) };
                *next_place += 1;
                if !without.contains(&(*next_place - 1)) {
                    return Ok(Some(row));
                }
            },
        }
    }

    fn take(&mut self, count: usize) -> Result<Vec<KeptRow>> {
        let mut rows = Vec::new();
        while rows.len() < count
            && let Some(row) = self.next()?
        {
            rows.push(row);
        }
        Ok(rows)
    }
}

/// Hands out the rows in the order in which they are taken back, as many as one statement takes.
struct Batches<'a> {
    way: &'a Way,
    passes: std::vec::IntoIter<Pass>,
    current: Option<(Pass, Rows)>,
    /// The first row that did not fit into the last batch.
    waiting: Option<KeptRow>,
}

#[derive(Clone, Copy)]
struct Pass {
    kind: Kind,
    /// Only the rows of `Way::first`, or only the others.
    is_first: bool,
    /// None for all tables in the order of the record.
    table: Option<usize>,
}

impl<'a> Batches<'a> {
    fn of(way: &'a Way) -> Self {
        let mut passes = Vec::new();
        if !way.first.is_empty() {
            passes.extend([Kind::Updated, Kind::AlsoUpdated].map(|kind| Pass {
                kind,
                table: None,
                is_first: true,
            }));
        }
        for kind in Kind::IN_UNDO_ORDER {
            let in_order = way.order.iter().map(|table| Pass { kind, table: Some(*table), is_first: false });
            match kind {
                // New rows go before the ones that they refer to, and old ones come back after them.
                Kind::Inserted => passes.extend(in_order.rev()),
                Kind::Deleted => passes.extend(in_order),
                _ => passes.push(Pass { kind, table: None, is_first: false }),
            }
        }
        Self { way, passes: passes.into_iter(), current: None, waiting: None }
    }

    /// Rows of one kind and one table. None at the end.
    fn next(&mut self) -> Result<Option<Vec<KeptRow>>> {
        let mut batch: Vec<KeptRow> = Vec::new();
        let mut bytes = 0;
        loop {
            if self.current.is_none() {
                let Some(pass) = self.passes.next() else { return Ok(None) };
                self.current = Some((pass, Rows::of(&self.way.source)?));
            }
            let Some((pass, rows)) = &mut self.current else { return Ok(None) };
            let row = match self.waiting.take() {
                Some(row) => Some(row),
                None => rows.next()?,
            };
            let Some(row) = row else {
                self.current = None;
                if batch.is_empty() {
                    continue;
                }
                return Ok(Some(batch));
            };
            if row.kind != pass.kind || pass.table.is_some_and(|table| table != row.table) {
                continue;
            }
            let is_first = !self.way.first.is_empty()
                && row.present_key().is_some_and(|key| {
                    self.way.first.contains(&touched(&self.way.tables[row.table], key.clone()))
                });
            if is_first != pass.is_first {
                continue;
            }
            bytes += row.old.iter().filter_map(|(_, value)| value.as_ref()).map(String::len).sum::<usize>();
            let is_full = batch.len() as u64 == MAX_CHAINED_ROWS || bytes > STATEMENT_BYTES;
            if batch.first().is_some_and(|first| first.table != row.table || is_full) {
                self.waiting = Some(row);
                return Ok(Some(batch));
            }
            batch.push(row);
        }
    }
}

/// What takes a batch back. Every row of it is named by its whole key.
pub(super) fn statements(
    dialect: &impl Dialect,
    table: &KeptTable,
    batch: &[KeptRow],
) -> Result<Vec<String>> {
    let name = effects::table_name(dialect, table);
    let key_condition = |key: &Option<Vec<String>>| -> Result<String> {
        let key = key.as_ref().context(said!("A row of the record has no key"))?;
        effects::own_key_condition(dialect, table, key)
    };
    let literal = |column: usize, value: &Option<String>| match value {
        Some(value) => dialect.exact_literal(table.columns[column].exact, value),
        None => Ok("NULL".to_owned()),
    };
    let is_written = |(column, _): &&(usize, Option<String>)| !table.columns[*column].is_generated;
    let Some(first) = batch.first() else { return Ok(Vec::new()) };
    Ok(match first.kind {
        Kind::Inserted => {
            let rows = batch.iter().map(|row| Ok(format!("({})", key_condition(&row.key_after)?)));
            let rows = rows.collect::<Result<Vec<_>>>()?;
            vec![format!("DELETE FROM {name} WHERE {}", rows.join(" OR "))]
        }
        Kind::Deleted => {
            let columns = first.old.iter().filter(is_written);
            let columns = columns.map(|(column, _)| dialect.identifier(&table.columns[*column].name));
            let columns = columns.collect::<Vec<_>>().join(", ");
            let rows = batch.iter().map(|row| {
                let values = row.old.iter().filter(is_written).map(|(column, value)| literal(*column, value));
                Ok(format!("({})", values.collect::<Result<Vec<_>>>()?.join(", ")))
            });
            let rows = rows.collect::<Result<Vec<_>>>()?.join(", ");
            // Otherwise the server refuses a number that it usually gives itself.
            let own_numbers =
                if dialect.engine() == Engine::Postgres { " OVERRIDING SYSTEM VALUE" } else { "" };
            vec![format!("INSERT INTO {name} ({columns}){own_numbers} VALUES {rows}")]
        }
        Kind::Updated | Kind::AlsoUpdated => {
            let updates = batch.iter().map(|row| {
                let values = row.old.iter().filter(is_written).map(|(column, value)| {
                    let column_name = dialect.identifier(&table.columns[*column].name);
                    Ok(format!("{column_name} = {}", literal(*column, value)?))
                });
                let values = values.collect::<Result<Vec<_>>>()?.join(", ");
                Ok(format!("UPDATE {name} SET {values} WHERE {}", key_condition(&row.key_after)?))
            });
            updates.collect::<Result<_>>()?
        }
    })
}

/// The exact statements that `go` will send.
pub fn preview(dialect: &impl Dialect, way: &Way) -> Result<Preview> {
    if let Source::Structure { store, id, structure } = &way.source {
        return structure::preview(dialect, store, id, &way.tables, structure, way.new_name.as_deref());
    }
    let mut batches = Batches::of(way);
    let mut preview = Previewing::default();
    while let Some(batch) = batches.next()? {
        for statement in statements(dialect, &way.tables[batch[0].table], &batch)? {
            preview.add(statement);
        }
    }
    Ok(preview.finish())
}

/// Takes the statements one after the other and holds only the first of them.
#[derive(Default)]
pub(super) struct Previewing {
    all: StatementDigest,
    shown: Vec<String>,
    shown_bytes: usize,
    total: u64,
}

impl Previewing {
    pub fn add(&mut self, statement: String) {
        self.all.add(&statement);
        self.total += 1;
        // Always from the start without a gap.
        if self.shown.len() as u64 + 1 == self.total
            && (self.shown_bytes + statement.len() <= SHOWN_BYTES || self.shown.is_empty())
        {
            self.shown_bytes += statement.len();
            self.shown.push(statement);
        }
    }

    pub fn finish(self) -> Preview {
        Preview { shown: self.shown, total: self.total, digest: self.all.finish() }
    }
}

/// Takes the changes back, all of the way or nothing, and leaves a record of doing so.
pub async fn go(
    session: &mut impl SqlSession,
    store: &Store,
    way: &Way,
    approved: &Preview,
    keeping: Keeping<'_>,
    tools: Option<&Tools<'_>>,
) -> Result<u64> {
    if let (Source::Structure { store, id, structure }, Some(tools)) = (&way.source, tools) {
        let new_name = way.new_name.as_deref();
        let own = dropped::Return { store, id, structure, new_name };
        dropped::go(session, own, approved, tools, &keeping).await?;
        _ = store.set_state(id, State::Undone);
        return Ok(way.rows);
    }
    for setting in session.dialect().undo_settings() {
        session.execute(setting).await?;
    }
    session.begin().await?;
    let went = match &way.source {
        Source::Structure { store, id, structure } => {
            structure::go(session, store, id, &way.tables, structure, approved, &keeping).await
        }
        _ => go_inside(session, way, approved, &keeping).await,
    };
    end(session, &keeping, went.map(|proof| ((), proof))).await?;
    for id in &way.ids {
        // When this fails, the server still says that the change is gone.
        _ = store.set_state(id, State::Undone);
    }
    Ok(way.rows)
}

async fn go_inside<'a>(
    session: &mut impl SqlSession,
    way: &Way,
    approved: &Preview,
    keeping: &Keeping<'a>,
) -> Result<Proof<'a>> {
    set_exact(session, true).await?;
    let facts = same_tables(session, &way.tables).await?;
    let mut own_record = keeping.record_of(way.tables.clone())?;
    let mut all = StatementDigest::default();
    let mut batches = Batches::of(way);
    while let Some(batch) = batches.next()? {
        let place = batch[0].table;
        let table = &facts[place];
        let keys: Vec<Vec<String>> = batch.iter().filter_map(|row| row.present_key().cloned()).collect();
        let mut now = rows_by_key(session, &table.kept, &keys, Lock::Rows).await?;
        for (row, key) in batch.iter().zip(&keys) {
            let is_as_left = now.get(key).map(Fingerprint::of) == row.after;
            if !is_as_left {
                bail!(said!(CHANGED_MEANWHILE));
            }
            // Those that go away with it are gone already.
            if row.kind == Kind::Inserted {
                let others = referring_rows(session, table, key).await?;
                let batch_keeps = |other: &TouchedRow| {
                    (&other.0, &other.1) != (&table.kept.schema, &table.kept.name) || !keys.contains(&other.2)
                };
                if others.iter().any(batch_keeps) {
                    bail!(said!(CHANGED_MEANWHILE));
                }
            }
        }

        let statements = statements(session.dialect(), &table.kept, &batch)?;
        let rows_per_statement = if statements.len() == 1 { batch.len() } else { 1 };
        for statement in &statements {
            all.add(statement);
            let hit_rows = session.execute(statement).await?;
            if hit_rows != rows_per_statement as u64 {
                bail!(said!(
                    "The server changed %{hit_rows} rows instead of %{rows_per_statement}, so nothing was undone",
                    hit_rows,
                    rows_per_statement
                ));
            }
        }

        let old_keys: Vec<Vec<String>> = batch.iter().filter_map(|row| row.key_before.clone()).collect();
        let mut back = rows_by_key(session, &table.kept, &old_keys, Lock::Rows).await?;
        for (row, key) in batch.iter().zip(&keys) {
            let restored: Option<Row> = row.key_before.as_ref().and_then(|key| back.remove(key));
            // A trigger may change what is written, and the review said so.
            if restored.as_ref().map(Fingerprint::of) != row.before && !table.has_triggers {
                bail!(said!(
                    "A row of %{kept} did not come back as it was, so nothing was undone",
                    kept = table.kept.name
                ));
            }
            let kept = match (now.remove(key), restored) {
                (Some(before), None) => Some(KeptRow::of_deletion(place, &table.kept, before)),
                (None, Some(after)) => Some(KeptRow::of_insertion(place, &table.kept, &after)),
                (Some(before), Some(after)) => {
                    // What let go first takes hold again last.
                    let let_go = way.first.contains(&touched(&table.kept, key.clone()));
                    let kind = if let_go { Kind::AlsoUpdated } else { Kind::Updated };
                    KeptRow::of_update(place, kind, &table.kept, before, &after)
                }
                (None, None) => {
                    bail!(said!(
                        "A row of %{kept} did not come back, so nothing was undone",
                        kept = table.kept.name
                    ))
                }
            };
            if let (Some(record), Some(kept)) = (&mut own_record, kept) {
                record.keep(&kept)?;
            }
        }
    }
    let digest: [u8; 32] = all.finish();
    if digest != approved.digest {
        bail!(said!("The statements are no longer the ones that were approved, so nothing was undone"));
    }
    keeping.finish_record(own_record, &way.ids)
}

pub(super) const CHANGED_MEANWHILE: &str =
    phrase!("Somebody changed this in the meantime, so nothing was undone. Look again");

/// Finds out what became of a change that Swale did not see the end of. Returns None while nobody can know.
pub async fn settle(session: &mut impl SqlSession, store: &Store, entry: &Entry) -> Result<Option<State>> {
    if entry.state != State::Sent
        || !entry.is_kept
        || (entry.renamed.is_none() && entry.may_be_on_its_way(ON_ITS_WAY))
    {
        return Ok(None);
    }
    let happened = match &entry.renamed {
        Some(renamed) => {
            let is_complete = store.is_complete(&entry.id);
            match dropped::settle(session, entry, renamed, is_complete).await? {
                Some(happened) => happened,
                None => return Ok(None),
            }
        }
        None => {
            session.begin_reading().await?;
            let happened = happened(session, store, &entry.id).await;
            _ = session.rollback().await;
            happened?
        }
    };
    if happened {
        store.set_state(&entry.id, State::Done)?;
        for id in &entry.undoes {
            _ = store.set_state(id, State::Undone);
        }
        Ok(Some(State::Done))
    } else {
        store.delete(&entry.id)?;
        Ok(None)
    }
}

/// Only a row that is as before, with none as after, says that it never happened.
async fn happened(session: &mut impl SqlSession, store: &Store, id: &str) -> Result<bool> {
    set_exact(session, true).await?;
    let mut reader = store.read(id)?;
    let header = reader.line::<Header>()?.context(said!("The record of this change is empty"))?;
    if header.structure.is_some() {
        return Ok(structure::is_as_left(session, &header).await?.is_none());
    }
    let tables = header.tables;
    let mut rows = Rows::of_record(store, id, HashSet::new())?;
    let mut saw_old_state = false;
    loop {
        let batch = rows.take(KEYS_AT_ONCE)?;
        if batch.is_empty() {
            return Ok(!saw_old_state);
        }
        for row in batch {
            let table = &tables[row.table];
            let keys: Vec<Vec<String>> =
                [&row.key_before, &row.key_after].into_iter().flatten().cloned().collect();
            let now = rows_by_key(session, table, &keys, Lock::No).await?;
            let state =
                |key: &Option<Vec<String>>| key.as_ref().and_then(|key| now.get(key)).map(Fingerprint::of);
            if row.after.is_some() && state(&row.key_after) == row.after {
                return Ok(true);
            }
            let is_gone = row.after.is_none() && state(&row.key_before).is_none();
            if is_gone {
                return Ok(true);
            }
            saw_old_state |= match row.before {
                Some(_) => state(&row.key_before) == row.before,
                None => state(&row.key_after).is_none(),
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(values: &[&str]) -> Row {
        values.iter().map(|value| Some((*value).to_owned())).collect()
    }

    fn table() -> KeptTable {
        let column = |name: &str| super::super::record::KeptColumn {
            name: name.into(),
            data_type: "text".into(),
            exact: crate::db::edit::Exact::Text,
            is_generated: false,
            sets_itself: false,
        };
        KeptTable {
            schema: "s".into(),
            name: "t".into(),
            columns: vec![column("id"), column("a")],
            key: vec![0],
        }
    }

    #[test]
    fn changes_on_top_of_each_other_become_one_step() {
        let table = table();
        let update = |before: &[&str], after: &[&str]| {
            KeptRow::of_update(0, Kind::Updated, &table, cells(before), &cells(after)).unwrap()
        };
        let mut combined = Combined::default();
        // Newest first: the row was changed, renamed and deleted.
        assert!(combined.add(KeptRow::of_deletion(0, &table, cells(&["2", "y"]))).unwrap());
        assert!(combined.add(update(&["1", "y"], &["2", "y"])).unwrap());
        assert!(combined.add(update(&["1", "x"], &["1", "y"])).unwrap());
        let row = combined.rows.into_values().next().unwrap();
        assert_eq!((row.kind, row.after), (Kind::Deleted, None));
        assert_eq!(row.before, Some(Fingerprint::of(&cells(&["1", "x"]))));
        assert_eq!(row.old, [(0, Some("1".into())), (1, Some("x".into()))]);

        // A row that came and went leaves nothing to do, and a gap means somebody else was there.
        let mut combined = Combined::default();
        assert!(combined.add(KeptRow::of_deletion(0, &table, cells(&["3", "x"]))).unwrap());
        assert!(combined.add(KeptRow::of_insertion(0, &table, &cells(&["3", "x"]))).unwrap());
        assert!(combined.rows.values().all(|row| row.before == row.after));
        let mut combined = Combined::default();
        assert!(combined.add(update(&["1", "y"], &["1", "z"])).unwrap());
        assert!(!combined.add(update(&["1", "w"], &["1", "x"])).unwrap());
    }
}
