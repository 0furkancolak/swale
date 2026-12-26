//! What someone changed in a table and has not saved yet.

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use super::rows::Rows;
use crate::db::{
    Row, Table,
    edit::{Change, NewCell, StoredRow, row_key},
};

/// New rows stand above the stored ones on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowPlace {
    New(usize),
    Stored(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditedCell {
    /// The whole value from before the edit, never a cut one.
    pub original: Option<String>,
    pub value: Option<String>,
}

/// The columns that got a value. The server fills in the others.
pub type NewRow = BTreeMap<usize, Option<String>>;

/// The values are shared between the steps that can be taken back, because they can be long.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Changes {
    edited: BTreeMap<usize, BTreeMap<usize, Rc<EditedCell>>>,
    deleted: BTreeSet<usize>,
    added: Vec<Rc<NewRow>>,
}

/// The changes with the steps that led to them.
#[derive(Default)]
pub struct History {
    current: Changes,
    earlier: Vec<Changes>,
    /// The last one is the next to come back.
    undone: Vec<Changes>,
}

impl std::ops::Deref for History {
    type Target = Changes;

    fn deref(&self) -> &Changes {
        &self.current
    }
}

impl History {
    /// Everything `act` does is taken back in one step.
    pub fn change<T>(&mut self, act: impl FnOnce(&mut Changes) -> T) -> T {
        let before = self.current.clone();
        let result = act(&mut self.current);
        if before != self.current {
            self.earlier.push(before);
            self.undone.clear();
        }
        result
    }

    /// False when there is nothing to take back.
    pub fn undo(&mut self) -> bool {
        Self::step(&mut self.current, &mut self.earlier, &mut self.undone)
    }

    pub fn redo(&mut self) -> bool {
        Self::step(&mut self.current, &mut self.undone, &mut self.earlier)
    }

    fn step(current: &mut Changes, from: &mut Vec<Changes>, to: &mut Vec<Changes>) -> bool {
        let Some(wanted) = from.pop() else { return false };
        to.push(std::mem::replace(current, wanted));
        true
    }
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.count() == 0
    }

    /// How many rows change, which is also the number of statements.
    pub fn count(&self) -> usize {
        let updated = self.edited.keys().filter(|row| !self.deleted.contains(row));
        updated.count() + self.deleted.len() + self.added.len()
    }

    pub fn added_count(&self) -> usize {
        self.added.len()
    }

    pub fn place_of(&self, row: usize) -> RowPlace {
        match row.checked_sub(self.added.len()) {
            Some(stored) => RowPlace::Stored(stored),
            None => RowPlace::New(row),
        }
    }

    pub fn row_on_screen(&self, place: RowPlace) -> usize {
        match place {
            RowPlace::New(row) => row,
            RowPlace::Stored(row) => row + self.added.len(),
        }
    }

    pub fn is_deleted(&self, place: RowPlace) -> bool {
        matches!(place, RowPlace::Stored(row) if self.deleted.contains(&row))
    }

    pub fn is_changed(&self, place: RowPlace) -> bool {
        match place {
            RowPlace::New(_) => true,
            RowPlace::Stored(row) => self.edited.contains_key(&row) || self.deleted.contains(&row),
        }
    }

    /// None when the cell of a stored row was not edited.
    pub fn edited_cell(&self, stored_row: usize, column: usize) -> Option<&EditedCell> {
        self.edited.get(&stored_row)?.get(&column).map(Rc::as_ref)
    }

    /// None while the server is to fill in the cell of a new row.
    pub fn new_cell(&self, new_row: usize, column: usize) -> Option<&Option<String>> {
        self.added[new_row].get(&column)
    }

    pub fn new_row(&self, new_row: usize) -> NewRow {
        self.added[new_row].as_ref().clone()
    }

    /// An edit that ends where it began is no change.
    pub fn edit(&mut self, stored_row: usize, column: usize, cell: EditedCell) {
        let cells = self.edited.entry(stored_row).or_default();
        if cell.original == cell.value {
            cells.remove(&column);
        } else {
            cells.insert(column, Rc::new(cell));
        }
        if cells.is_empty() {
            self.edited.remove(&stored_row);
        }
    }

    pub fn fill_in(&mut self, new_row: usize, column: usize, value: Option<String>) {
        Rc::make_mut(&mut self.added[new_row]).insert(column, value);
    }

    pub fn add(&mut self, row: NewRow) -> RowPlace {
        self.added.push(Rc::new(row));
        RowPlace::New(self.added.len() - 1)
    }

    /// A new row goes away at once, a stored one when it is saved.
    pub fn delete(&mut self, places: &[RowPlace]) {
        let is_going = |new_row: usize| places.contains(&RowPlace::New(new_row));
        let mut new_row = 0..;
        self.added.retain(|_| !new_row.next().is_some_and(is_going));
        self.deleted.extend(places.iter().filter_map(|place| match place {
            RowPlace::Stored(row) => Some(*row),
            RowPlace::New(_) => None,
        }));
    }

    /// Leaves the rows as the server has them. New ones go away.
    pub fn undo(&mut self, places: &[RowPlace]) {
        self.delete(places);
        for place in places {
            if let RowPlace::Stored(row) = place {
                self.deleted.remove(row);
                self.edited.remove(row);
            }
        }
    }

    /// Each change with the row it belongs to.
    pub fn to_save(&self, table: &Table, rows: &Rows) -> anyhow::Result<Vec<(RowPlace, Change)>> {
        let stored = |row: usize| {
            let cells = rows.row(row);
            anyhow::Ok(StoredRow { key: row_key(table, &cells)?, cells })
        };
        let mut changes = Vec::new();
        for (row, cells) in &self.edited {
            if self.deleted.contains(row) {
                continue;
            }
            let cells = cells.iter().map(|(column, cell)| NewCell {
                column: *column,
                original: cell.original.clone(),
                value: cell.value.clone(),
            });
            let change = Change::Update { row: stored(*row)?, cells: cells.collect() };
            changes.push((RowPlace::Stored(*row), change));
        }
        for row in &self.deleted {
            changes.push((RowPlace::Stored(*row), Change::Delete { row: stored(*row)? }));
        }
        for (row, cells) in self.added.iter().enumerate() {
            let cells = cells.iter().map(|(column, value)| (*column, value.clone()));
            changes.push((RowPlace::New(row), Change::Insert { cells: cells.collect() }));
        }
        Ok(changes)
    }
}

/// The rows after saving: new ones first, changed ones as the server stored them, deleted ones gone.
pub fn rows_after_saving(before: &Rows, column_count: usize, saved: &[(RowPlace, Option<Row>)]) -> Rows {
    let mut after = Rows::new(column_count);
    let mut stored = BTreeMap::new();
    for (place, row) in saved {
        match (place, row) {
            (RowPlace::New(_), Some(row)) => after.push(row),
            (RowPlace::New(_), None) => {}
            (RowPlace::Stored(index), row) => _ = stored.insert(*index, row),
        }
    }
    for index in 0..before.len() {
        match stored.get(&index) {
            None => after.push(&before.row(index)),
            Some(Some(row)) => after.push(row),
            Some(None) => {}
        }
    }
    after
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Column, KeyColumn, Relation, RelationKind};

    fn table() -> Table {
        let column = |name: &str| Column { name: name.into(), data_type: "text".into(), is_numeric: false };
        Table {
            relation: Relation {
                id: "1".into(),
                schema: String::new(),
                name: "stock".into(),
                kind: RelationKind::Table,
                estimated_rows: None,
            },
            columns: vec![column("id"), column("note")],
            key: vec![KeyColumn { name: "id".into(), data_type: "text".into() }],
        }
    }

    fn row(id: &str, note: Option<&str>) -> Row {
        vec![Some(id.into()), note.map(str::to_owned)]
    }

    fn rows() -> Rows {
        let mut rows = Rows::new(2);
        for id in ["1", "2", "3"] {
            rows.push(&row(id, None));
        }
        rows
    }

    fn edited(original: Option<&str>, value: Option<&str>) -> EditedCell {
        EditedCell { original: original.map(str::to_owned), value: value.map(str::to_owned) }
    }

    #[test]
    fn an_edit_that_is_taken_back_is_no_change() {
        let mut changes = Changes::default();
        changes.edit(0, 1, edited(None, Some("")));
        assert_eq!(changes.count(), 1, "empty text is not NULL");
        changes.edit(0, 1, edited(None, None));
        assert!(changes.is_empty());
    }

    #[test]
    fn new_rows_push_the_stored_ones_down() {
        let mut changes = Changes::default();
        changes.add(NewRow::new());
        let second = changes.add(NewRow::from([(0, Some("9".into()))]));
        assert_eq!(second, RowPlace::New(1));
        assert_eq!((changes.place_of(1), changes.place_of(2)), (second, RowPlace::Stored(0)));
        assert_eq!(changes.row_on_screen(RowPlace::Stored(2)), 4);
        changes.delete(&[RowPlace::New(0), RowPlace::Stored(1)]);
        assert_eq!(changes.new_cell(0, 0), Some(&Some("9".into())), "the other new row was removed");
        assert!(changes.is_deleted(RowPlace::Stored(1)));
        changes.undo(&[RowPlace::New(0), RowPlace::Stored(1)]);
        assert!(changes.is_empty());
    }

    #[test]
    fn takes_steps_back_and_forth() {
        let mut history = History::default();
        history.change(|changes| changes.edit(0, 1, edited(None, Some("a"))));
        history.change(|changes| changes.edit(0, 1, edited(None, Some("a"))));
        history.change(|changes| changes.delete(&[RowPlace::Stored(1), RowPlace::Stored(2)]));
        assert_eq!(history.count(), 3);
        assert!(history.undo());
        assert_eq!(history.count(), 1, "one deletion is one step");
        assert!(history.redo() && !history.redo());
        assert_eq!(history.count(), 3);
        assert!(history.undo() && history.undo() && !history.undo(), "an edit without an effect is no step");
        assert!(history.is_empty());
        history.change(|changes| _ = changes.add(NewRow::new()));
        assert!(!history.redo(), "a new change ends what could come back");
    }

    #[test]
    fn saves_a_deleted_row_once_and_shows_what_came_back() {
        let mut changes = Changes::default();
        changes.edit(0, 1, edited(None, Some("a")));
        changes.edit(1, 1, edited(None, Some("b")));
        changes.delete(&[RowPlace::Stored(1)]);
        changes.add(NewRow::new());
        let to_save = changes.to_save(&table(), &rows()).unwrap();
        assert_eq!((to_save.len(), changes.count()), (3, 3));
        assert!(matches!(&to_save[0].1, Change::Update { row, .. } if row.key == ["1"]));
        assert!(matches!(&to_save[1].1, Change::Delete { row } if row.key == ["2"]));

        let returned = [Some(row("1", Some("A"))), None, Some(row("7", Some("default")))];
        let saved: Vec<_> = to_save.into_iter().map(|(place, _)| place).zip(returned).collect();
        let after = rows_after_saving(&rows(), 2, &saved);
        let after: Vec<Row> = (0..after.len()).map(|index| after.row(index)).collect();
        assert_eq!(after, [row("7", Some("default")), row("1", Some("A")), row("3", None)]);
    }
}
