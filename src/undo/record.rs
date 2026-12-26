//! What a record holds, one JSON value per line: the tables first, then one line per row.

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::structure::Structure;
use crate::db::{Row, edit::Exact};

/// Enough to tell two rows apart, and small.
const HASH_BYTES: usize = 16;

/// Stands for the content of a whole row without repeating it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fingerprint([u8; HASH_BYTES]);

impl Fingerprint {
    pub fn of(cells: &Row) -> Self {
        let mut hash = Sha256::new();
        for cell in cells {
            // The length keeps ("ab", "c") apart from ("a", "bc").
            match cell {
                Some(value) => {
                    hash.update([1]);
                    hash.update((value.len() as u64).to_le_bytes());
                    hash.update(value);
                }
                None => hash.update([0]),
            }
        }
        let mut start = [0; HASH_BYTES];
        start.copy_from_slice(&hash.finalize()[..HASH_BYTES]);
        Self(start)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptColumn {
    pub name: String,
    pub data_type: String,
    pub exact: Exact,
    pub is_generated: bool,
    /// An update sets it to the present time unless it says otherwise.
    pub sets_itself: bool,
}

/// A table as it was when the change ran. When it looks different later, nothing is written into it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptTable {
    pub schema: String,
    pub name: String,
    pub columns: Vec<KeptColumn>,
    /// Places in `columns`.
    pub key: Vec<usize>,
}

impl KeptTable {
    /// None when the key has no value, which SQLite allows.
    pub fn key_of(&self, cells: &Row) -> Option<Vec<String>> {
        self.key.iter().map(|index| cells.get(*index).cloned().flatten()).collect()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Header {
    /// Where the change was made. The list says it too, but anybody could write into the list.
    pub connection_id: String,
    pub database: String,
    /// Parents before the tables that refer to them, as the change left them.
    pub tables: Vec<KeptTable>,
    /// None when only rows changed. Otherwise there is one table.
    #[serde(default)]
    pub structure: Option<Structure>,
}

/// How many rows of each kind a record has. Not secret, so it stands in the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowCounts {
    pub inserted: u64,
    pub updated: u64,
    pub deleted: u64,
    pub also_updated: u64,
}

impl RowCounts {
    pub fn add(&mut self, kind: Kind) {
        *match kind {
            Kind::Inserted => &mut self.inserted,
            Kind::Updated => &mut self.updated,
            Kind::Deleted => &mut self.deleted,
            Kind::AlsoUpdated => &mut self.also_updated,
        } += 1;
    }

    pub fn of(&self, kind: Kind) -> u64 {
        match kind {
            Kind::Inserted => self.inserted,
            Kind::Updated => self.updated,
            Kind::Deleted => self.deleted,
            Kind::AlsoUpdated => self.also_updated,
        }
    }

    pub fn total(&self) -> u64 {
        self.inserted + self.updated + self.deleted + self.also_updated
    }
}

/// The kinds of rows in the order in which they are taken back: new rows make room for the old ones, and old rows are
/// back before others refer to them again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    Inserted,
    Updated,
    Deleted,
    /// The server changed it because a row that it refers to was deleted.
    AlsoUpdated,
}

impl Kind {
    pub const IN_UNDO_ORDER: [Self; 4] = [Self::Inserted, Self::Updated, Self::Deleted, Self::AlsoUpdated];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptRow {
    /// Place in `Header::tables`.
    pub table: usize,
    pub kind: Kind,
    /// The whole key before the change. None for a new row.
    pub key_before: Option<Vec<String>>,
    /// None for a deleted row.
    pub key_after: Option<Vec<String>>,
    /// The old values of the columns that changed, or of all columns when the row was deleted.
    pub old: Vec<(usize, Option<String>)>,
    pub before: Option<Fingerprint>,
    pub after: Option<Fingerprint>,
}

impl KeptRow {
    /// None when the row is the same as before.
    pub fn of_update(table: usize, kind: Kind, kept: &KeptTable, before: Row, after: &Row) -> Option<Self> {
        let (old_state, new_state) = (Fingerprint::of(&before), Fingerprint::of(after));
        if old_state == new_state {
            return None;
        }
        let key_before = kept.key_of(&before);
        let is_needed = |(index, value): &(usize, Option<String>)| {
            *value != after[*index] || kept.columns[*index].sets_itself
        };
        let changed = before.into_iter().enumerate().filter(is_needed);
        Some(Self {
            table,
            kind,
            key_before,
            key_after: kept.key_of(after),
            old: changed.collect(),
            before: Some(old_state),
            after: Some(new_state),
        })
    }

    pub fn of_deletion(table: usize, kept: &KeptTable, before: Row) -> Self {
        Self {
            table,
            kind: Kind::Deleted,
            key_before: kept.key_of(&before),
            key_after: None,
            before: Some(Fingerprint::of(&before)),
            old: before.into_iter().enumerate().collect(),
            after: None,
        }
    }

    pub fn of_insertion(table: usize, kept: &KeptTable, after: &Row) -> Self {
        Self {
            table,
            kind: Kind::Inserted,
            key_before: None,
            key_after: kept.key_of(after),
            old: Vec::new(),
            before: None,
            after: Some(Fingerprint::of(after)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_that_only_look_alike_have_other_fingerprints() {
        let text = |value: &str| Some(value.to_owned());
        let rows = [
            vec![text("ab"), text("c")],
            vec![text("a"), text("bc")],
            vec![text("abc"), text("")],
            vec![text("abc"), None],
        ];
        for (index, row) in rows.iter().enumerate() {
            for other in &rows[index + 1..] {
                assert_ne!(Fingerprint::of(row), Fingerprint::of(other), "{row:?} {other:?}");
            }
            assert_eq!(Fingerprint::of(row), Fingerprint::of(&row.clone()));
        }
    }
}
