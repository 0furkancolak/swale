//! Changes to rows: what may change, the statements for it, and saving without overwriting anyone else's work.
//!
//! An SQL engine brings a `Dialect` and an `SqlSession`, and `save_rows` does the rest.

use anyhow::{Context as _, Result, bail};

use serde::{Deserialize, Serialize};

use super::{Column, Engine, KeyColumn, MAX_CELL_CHARS, QueryResult, Row, Table};
use crate::undo::{Keeping, Proof};

/// Longer values are not opened for editing.
pub const MAX_VALUE_CHARS: usize = 1_000_000;

/// For a connection that broke while it was saving.
pub const OUTCOME_UNKNOWN: &str =
    phrase!("The connection broke while saving, so the changes may or may not be saved. Reload to see");

#[derive(Clone, Debug)]
pub enum Access {
    /// Holds the reason, as a whole sentence.
    ReadOnly(String),
    Editable(EditRules),
}

#[derive(Clone, Debug)]
pub struct EditRules {
    /// One per column of the table, in the same order.
    pub columns: Vec<ColumnRules>,
    pub can_add_rows: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ColumnRules {
    /// Why this column cannot be changed. None when it can.
    pub locked: Option<String>,
    pub accepts_null: bool,
    /// The server fills it in when a new row leaves it out.
    pub has_default: bool,
    /// The cell only describes the value, so the whole one is always read before it is edited.
    pub is_preview: bool,
    /// Every value the type has, besides NULL. Empty when they cannot be listed.
    pub choices: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Change {
    Update {
        row: StoredRow,
        cells: Vec<NewCell>,
    },
    /// Columns that are left out get what the server gives them.
    Insert {
        cells: Vec<(usize, Option<String>)>,
    },
    Delete {
        row: StoredRow,
    },
}

/// A row as it was read. Saving compares it with what the server has by then.
#[derive(Clone, Debug)]
pub struct StoredRow {
    /// Whole values, in the order of `Table::key`.
    pub key: Vec<String>,
    /// As `page` returned them, so long values are cut.
    pub cells: Row,
}

#[derive(Clone, Debug)]
pub struct NewCell {
    pub column: usize,
    /// The whole value that was edited, never a cut one.
    pub original: Option<String>,
    pub value: Option<String>,
}

/// What a statement that may write did.
#[derive(Debug, Default)]
pub struct Changed {
    pub result: QueryResult,
    /// None when the server did not count them.
    pub affected_rows: Option<u64>,
}

/// For a statement that hit another number of rows than the person saw when they approved it.
pub fn other_row_count(expected: u64, hit: Option<u64>, is_undone: bool) -> String {
    let hit = hit.map_or_else(|| tr!("an unknown number of"), |count| count.to_string());
    if is_undone {
        tr!("This hit %{hit} rows instead of %{expected}, so it was undone", hit, expected)
    } else {
        tr!(
            "This hit %{hit} rows instead of %{expected}, and this table has no transactions, so it stays",
            hit,
            expected
        )
    }
}

/// The server cut this value, so it must never be saved or exported.
pub fn is_cut(value: &str) -> bool {
    value.len() > MAX_CELL_CHARS && value.chars().count() > MAX_CELL_CHARS
}

/// Fails for a row that cannot be named safely.
pub fn row_key(table: &Table, row: &Row) -> Result<Vec<String>> {
    if table.key.is_empty() {
        bail!(said!("%{relation} has no primary key", relation = table.relation.name));
    }
    let values = table.key.iter().map(|key| {
        let index = table.columns.iter().position(|column| column.name == key.name);
        let value = index.and_then(|index| row.get(index)?.as_deref());
        let value =
            value.with_context(|| said!("This row has no value for its key %{key}", key = key.name))?;
        if is_cut(value) {
            bail!(said!("The key of this row is too long to edit it here"));
        }
        Ok(value.to_owned())
    });
    values.collect()
}

/// How a value is kept so that it comes back without a loss. The text of the grid is not enough for that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exact {
    /// The text of the server names exactly this value.
    Text,
    /// `0x` and pairs of digits.
    Bytes,
    /// Written without quotes.
    Number,
    /// A rounded number, which does not name a row.
    Float,
    /// Seconds since 1970, because the text of a time is not unique when the clocks go back.
    Moment,
    /// One word of a list. It sorts by its place in that list.
    Choice,
    /// The value as SQL.
    Literal,
}

impl Exact {
    pub fn names_a_row(self) -> bool {
        matches!(self, Self::Text | Self::Bytes | Self::Number | Self::Literal)
    }
}

/// How an engine writes names and values.
pub trait Dialect {
    fn engine(&self) -> Engine;

    fn identifier(&self, name: &str) -> String;

    /// A value to store. The server turns the text into the type of the column.
    fn literal(&self, column: &Column, value: &str) -> Result<String>;

    /// A value to compare a key column with.
    fn key_literal(&self, column: &KeyColumn, value: &str) -> Result<String>;

    /// Selects a column of the table called `t` as the text the grid shows.
    fn cell(&self, column: &Column, max_chars: Option<usize>) -> String;

    /// What follows `INSERT INTO table` when every column gets its default.
    fn default_row(&self) -> &'static str;

    /// What follows a SELECT to hold its rows. Empty when the transaction already holds the whole table.
    fn hold_rows(&self) -> &'static str {
        " FOR UPDATE"
    }

    /// How values of a type are kept. None when Swale does not know a way without a loss.
    fn exact(&self, data_type: &str) -> Option<Exact>;

    /// Selects a column of the table called `t` as the text that `exact_literal` takes.
    fn exact_cell(&self, column: &str, exact: Exact) -> String;

    /// About how many bytes `exact_cell` gives.
    fn exact_size(&self, column: &str, exact: Exact) -> String;

    fn exact_literal(&self, exact: Exact, value: &str) -> Result<String>;

    /// To compare a key column with.
    fn exact_key(&self, _data_type: &str, exact: Exact, value: &str) -> Result<String> {
        self.exact_literal(exact, value)
    }

    /// Before the transaction that puts exact values back.
    fn undo_settings(&self) -> &'static [&'static str] {
        &[]
    }

    /// Statements around the reading of exact values, for settings that change how the server writes them.
    fn exact_settings(&self) -> Option<ExactSettings> {
        None
    }
}

#[derive(Clone, Copy)]
pub struct ExactSettings {
    pub set: &'static str,
    /// What the person's own statements see has to be as before.
    pub put_back: &'static str,
}

/// A connection that nothing else uses, so no other statement can slip into the transaction.
pub trait SqlSession {
    fn dialect(&self) -> &impl Dialect;
    fn begin(&mut self) -> impl Future<Output = Result<()>> + Send;
    /// The server refuses writes until the end of this transaction.
    fn begin_reading(&mut self) -> impl Future<Output = Result<()>> + Send;
    /// Must say so when the connection broke and nobody knows whether the changes were saved.
    fn commit(&mut self, proof: &Proof<'_>) -> impl Future<Output = Result<()>> + Send;
    fn rollback(&mut self) -> impl Future<Output = Result<()>> + Send;
    fn rows(&mut self, statement: &str) -> impl Future<Output = Result<Vec<Row>>> + Send;
    /// Returns how many rows it hit.
    fn execute(&mut self, statement: &str) -> impl Future<Output = Result<u64>> + Send;
    fn apply(
        &mut self,
        table: &Table,
        change: &Change,
        statement: &str,
    ) -> impl Future<Output = Result<Applied>> + Send;
}

pub struct Applied {
    pub affected_rows: u64,
    /// The key of the row now. None after a delete, and when the server does not tell.
    pub key: Option<Vec<String>>,
}

/// The statements that `save_rows` runs, in the same order.
pub fn statements(dialect: &impl Dialect, table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    in_saving_order(changes).into_iter().map(|index| statement(dialect, table, &changes[index])).collect()
}

/// Rows are deleted first, so a new row can take the place of a deleted one.
fn in_saving_order(changes: &[Change]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..changes.len()).collect();
    order.sort_by_key(|index| match changes[*index] {
        Change::Delete { .. } => 0,
        Change::Update { .. } => 1,
        Change::Insert { .. } => 2,
    });
    order
}

/// Saves everything or nothing, and returns each changed row as the server stored it. That is None for a deleted
/// row and for one that cannot be found again.
pub async fn save_rows(
    session: &mut impl SqlSession,
    table: &Table,
    changes: &[Change],
    keeping: Keeping<'_>,
) -> Result<Vec<Option<Row>>> {
    session.begin().await?;
    match apply_all(session, table, changes, &keeping).await {
        Ok((stored, proof)) => {
            keeping.commit(session, &proof).await?;
            Ok(stored)
        }
        Err(error) => {
            // A connection that broke takes its transaction with it.
            _ = session.rollback().await;
            keeping.never_happened();
            Err(error)
        }
    }
}

async fn apply_all<'a>(
    session: &mut impl SqlSession,
    table: &Table,
    changes: &[Change],
    keeping: &Keeping<'a>,
) -> Result<(Vec<Option<Row>>, Proof<'a>)> {
    // Every row is checked before the first change, because a trigger can change the other rows.
    for change in changes {
        lock_unchanged_row(session, table, change).await?;
    }
    let before = keeping.before_changes(session, table, changes).await?;
    let mut keys: Vec<Option<Vec<String>>> = vec![None; changes.len()];
    for index in in_saving_order(changes) {
        let change = &changes[index];
        let statement = statement(session.dialect(), table, change)?;
        let applied =
            session.apply(table, change, &statement).await.with_context(|| name_of(table, change))?;
        if applied.affected_rows != 1 {
            bail!(said!(
                "%{change}: the server changed %{affected_rows} rows instead of one, so nothing was saved",
                change = name_of(table, change),
                affected_rows = applied.affected_rows
            ));
        }
        keys[index] = applied.key;
    }
    let mut stored = Vec::new();
    for key in &keys {
        stored.push(match key {
            Some(key) => {
                let read = read_statement(session.dialect(), table, key, &[])?;
                session.rows(&read).await?.into_iter().next()
            }
            None => None,
        });
    }
    let proof = keeping.after_changes(before, session, table, changes, &keys).await?;
    Ok((stored, proof))
}

/// Holds the row until the end of the transaction. Fails when it is not the row that was edited.
async fn lock_unchanged_row(session: &mut impl SqlSession, table: &Table, change: &Change) -> Result<()> {
    let (row, edited): (_, &[NewCell]) = match change {
        Change::Update { row, cells } => (row, cells),
        Change::Delete { row } => (row, &[]),
        Change::Insert { .. } => return Ok(()),
    };
    let name = name_of(table, change);
    let long_columns: Vec<usize> = edited
        .iter()
        .filter(|cell| cell.original.as_deref().is_some_and(is_cut))
        .map(|cell| cell.column)
        .collect();
    let read = read_statement(session.dialect(), table, &row.key, &long_columns)?;
    let read = format!("{read}{}", session.dialect().hold_rows());
    let found = session.rows(&read).await.with_context(|| name.clone())?;
    let now = match found.as_slice() {
        [now] => now,
        [] => bail!(said!("%{name} no longer exists on the server, so nothing was saved", name)),
        several => {
            bail!(said!("%{name} names %{count} rows, so nothing was saved", name, count = several.len()))
        }
    };
    for (index, column) in table.columns.iter().enumerate() {
        let edited_cell = edited.iter().find(|cell| cell.column == index);
        let before = edited_cell.map_or(&row.cells[index], |cell| &cell.original);
        if before != &now[index] {
            bail!(said!(
                "%{name} was changed on the server meanwhile, so nothing was saved. %{column} is now %{index}",
                name,
                column = column.name,
                index = shorten(now[index].as_deref())
            ));
        }
    }
    Ok(())
}

/// Reads one row as `page` does, except that the long columns come whole.
fn read_statement(
    dialect: &impl Dialect,
    table: &Table,
    key: &[String],
    long_columns: &[usize],
) -> Result<String> {
    let cells = table.columns.iter().enumerate().map(|(index, column)| {
        let is_long = long_columns.contains(&index);
        dialect.cell(column, Some(1 + if is_long { MAX_VALUE_CHARS } else { MAX_CELL_CHARS }))
    });
    let cells = cells.collect::<Vec<_>>().join(", ");
    let name = table_name(dialect, table);
    Ok(format!("SELECT {cells} FROM {name} AS t WHERE {}", key_condition(dialect, table, key)?))
}

/// Selects one value, and one character more than may be edited when it is longer.
pub fn whole_value_statement(
    dialect: &impl Dialect,
    table: &Table,
    key: &[String],
    column: usize,
) -> Result<String> {
    let cell = dialect.cell(&table.columns[column], Some(MAX_VALUE_CHARS + 1));
    let name = table_name(dialect, table);
    Ok(format!("SELECT {cell} FROM {name} AS t WHERE {}", key_condition(dialect, table, key)?))
}

/// The value out of the rows that `whole_value_statement` gave.
pub fn read_whole_value(rows: Vec<Row>) -> Result<Option<String>> {
    let row = rows.into_iter().next().context(said!("This row no longer exists"))?;
    let value = row.into_iter().next().flatten();
    refuse_too_long(value.as_deref())?;
    Ok(value)
}

pub fn refuse_too_long(value: Option<&str>) -> Result<()> {
    if value.is_some_and(|value| value.chars().count() > MAX_VALUE_CHARS) {
        bail!(said!("This value is longer than a million characters, too long to edit it here"));
    }
    Ok(())
}

fn statement(dialect: &impl Dialect, table: &Table, change: &Change) -> Result<String> {
    let name = table_name(dialect, table);
    let value_of = |column: usize, value: &Option<String>| match value {
        Some(value) => dialect.literal(&table.columns[column], value),
        None => Ok("NULL".to_owned()),
    };
    let name_of_column = |column: usize| dialect.identifier(&table.columns[column].name);
    Ok(match change {
        Change::Update { row, cells } => {
            let assignments = cells.iter().map(|cell| {
                Ok(format!("{} = {}", name_of_column(cell.column), value_of(cell.column, &cell.value)?))
            });
            let assignments = assignments.collect::<Result<Vec<_>>>()?.join(", ");
            format!("UPDATE {name} SET {assignments} WHERE {}", key_condition(dialect, table, &row.key)?)
        }
        Change::Insert { cells } if cells.is_empty() => {
            format!("INSERT INTO {name} {}", dialect.default_row())
        }
        Change::Insert { cells } => {
            let columns = cells.iter().map(|(column, _)| name_of_column(*column));
            let columns = columns.collect::<Vec<_>>().join(", ");
            let values = cells.iter().map(|(column, value)| value_of(*column, value));
            let values = values.collect::<Result<Vec<_>>>()?.join(", ");
            format!("INSERT INTO {name} ({columns}) VALUES ({values})")
        }
        Change::Delete { row } => {
            format!("DELETE FROM {name} WHERE {}", key_condition(dialect, table, &row.key)?)
        }
    })
}

pub fn table_name(dialect: &impl Dialect, table: &Table) -> String {
    format!("{}.{}", dialect.identifier(&table.relation.schema), dialect.identifier(&table.relation.name))
}

/// Always names the whole key, because half of one can match many rows.
pub fn key_condition(dialect: &impl Dialect, table: &Table, key: &[String]) -> Result<String> {
    if table.key.is_empty() || table.key.len() != key.len() {
        bail!(said!("%{relation} needs a primary key to change its rows", relation = table.relation.name));
    }
    let parts = table.key.iter().zip(key).map(|(column, value)| {
        Ok(format!("{} = {}", dialect.identifier(&column.name), dialect.key_literal(column, value)?))
    });
    Ok(parts.collect::<Result<Vec<_>>>()?.join(" AND "))
}

/// How a message names the row, such as `Row id = 7`.
pub fn name_of(table: &Table, change: &Change) -> String {
    let row = match change {
        Change::Insert { .. } => return tr!("New row"),
        Change::Update { row, .. } | Change::Delete { row } => row,
    };
    let parts = table
        .key
        .iter()
        .zip(&row.key)
        .map(|(column, value)| format!("{} = {}", column.name, shorten(Some(value))));
    tr!("Row %{key}", key = parts.collect::<Vec<_>>().join(", "))
}

fn shorten(value: Option<&str>) -> String {
    const SHOWN_CHARS: usize = 60;
    let Some(value) = value else { return "NULL".into() };
    let mut characters = value.chars();
    let start: String = characters.by_ref().take(SHOWN_CHARS).collect();
    if characters.next().is_some() { format!("{start}…") } else { start }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{Relation, RelationKind},
        *,
    };

    struct Plain;

    impl Dialect for Plain {
        fn engine(&self) -> Engine {
            Engine::Postgres
        }
        fn exact(&self, _: &str) -> Option<Exact> {
            Some(Exact::Text)
        }
        fn exact_cell(&self, column: &str, _: Exact) -> String {
            column.into()
        }
        fn exact_size(&self, column: &str, _: Exact) -> String {
            column.into()
        }
        fn exact_literal(&self, _: Exact, value: &str) -> Result<String> {
            Ok(format!("'{value}'"))
        }
        fn identifier(&self, name: &str) -> String {
            name.into()
        }
        fn literal(&self, _: &Column, value: &str) -> Result<String> {
            Ok(format!("'{value}'"))
        }
        fn key_literal(&self, _: &KeyColumn, value: &str) -> Result<String> {
            Ok(format!("'{value}'"))
        }
        fn cell(&self, column: &Column, _: Option<usize>) -> String {
            column.name.clone()
        }
        fn default_row(&self) -> &'static str {
            "DEFAULT VALUES"
        }
    }

    fn table(key: &[&str]) -> Table {
        let column = |name: &str| Column { name: name.into(), data_type: "text".into(), is_numeric: false };
        Table {
            relation: Relation {
                id: "1".into(),
                schema: "shop".into(),
                name: "stock".into(),
                kind: RelationKind::Table,
                estimated_rows: None,
            },
            columns: ["region", "id", "note"].map(column).to_vec(),
            key: key
                .iter()
                .map(|name| KeyColumn { name: (*name).into(), data_type: "text".into() })
                .collect(),
        }
    }

    fn stored(values: [&str; 3]) -> StoredRow {
        let cells: Row = values.iter().map(|value| Some((*value).to_owned())).collect();
        StoredRow { key: row_key(&table(&["region", "id"]), &cells).unwrap(), cells }
    }

    #[test]
    fn statements_name_the_whole_key_and_delete_first() {
        let renamed = NewCell { column: 1, original: Some("7".into()), value: Some("8".into()) };
        let emptied = NewCell { column: 2, original: Some("old".into()), value: None };
        let changes = [
            Change::Insert { cells: vec![(0, Some("eu".into())), (2, None)] },
            Change::Insert { cells: vec![] },
            Change::Update { row: stored(["eu", "7", "old"]), cells: vec![renamed, emptied] },
            Change::Delete { row: stored(["us", "7", "old"]) },
        ];
        let expected = [
            "DELETE FROM shop.stock WHERE region = 'us' AND id = '7'",
            "UPDATE shop.stock SET id = '8', note = NULL WHERE region = 'eu' AND id = '7'",
            "INSERT INTO shop.stock (region, note) VALUES ('eu', NULL)",
            "INSERT INTO shop.stock DEFAULT VALUES",
        ];
        assert_eq!(statements(&Plain, &table(&["region", "id"]), &changes).unwrap(), expected);
    }

    #[test]
    fn a_row_without_a_whole_key_is_never_addressed() {
        let row: Row = vec![Some("é".repeat(MAX_CELL_CHARS + 1)), Some("7".into()), None];
        assert!(row_key(&table(&["region"]), &row).is_err(), "a cut key");
        assert!(row_key(&table(&["note"]), &row).is_err(), "a missing key");
        assert!(row_key(&table(&[]), &row).is_err(), "no key at all");
        assert_eq!(row_key(&table(&["id"]), &row).unwrap(), ["7"]);
        let delete = Change::Delete { row: StoredRow { key: vec!["7".into()], cells: row } };
        assert!(statements(&Plain, &table(&[]), std::slice::from_ref(&delete)).is_err());
        assert!(statements(&Plain, &table(&["region", "id"]), &[delete]).is_err(), "half a key");
    }

    #[test]
    fn only_a_value_past_the_limit_counts_as_cut() {
        assert!(!is_cut(&"ğ".repeat(MAX_CELL_CHARS)));
        assert!(is_cut(&"ğ".repeat(MAX_CELL_CHARS + 1)));
    }
}
