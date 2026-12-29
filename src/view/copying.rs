//! Copies rows with their whole values, and turns pasted ones into new rows that wait for the review.

use std::collections::BTreeMap;

use gpui_kit::{component::table::TableState, *};

use super::{
    cell_block::{Block, cells_of, cells_with, columns_of, current_cell},
    changes::RowPlace,
    editing::{self, explain, read_whole_values},
    grid::{Grid, selected_cell},
};
use crate::{
    clipboard::{RowFormat, in_list, read_cells, read_rows, write_rows},
    db::{
        Column, Engine, Row,
        edit::{Access, Change},
    },
};

/// Every pasted row becomes a statement that the person reads in the review.
const MAX_PASTED_ROWS: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyAs {
    Rows(RowFormat),
    /// The statements that would add these rows here.
    Inserts,
    InList {
        column: usize,
    },
}

type Table = TableState<Grid>;

pub fn can_copy_inserts(grid: &Grid) -> bool {
    let speaks_sql = grid.source.as_ref().is_some_and(|source| source.server.engine().speaks_sql());
    speaks_sql && grid.editing.can_add_rows()
}

/// The selected block or rows, or the value of the selected cell.
pub fn copy_selection(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
    if let Some(block) = table.delegate().cells.block {
        let columns = columns_of(table.delegate(), block);
        let infos: Vec<Column> =
            columns.iter().map(|column| table.delegate().columns[*column].clone()).collect();
        let rows = block.rows().collect();
        return with_whole_rows(table, rows, columns, window, cx, move |table, rows, cx| {
            match write_rows(RowFormat::Spreadsheet, &infos, &rows) {
                // The last line ends like the others, so an empty one at the end is not lost.
                Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text + "\n")),
                Err(error) => explain(table, format!("{error:#}"), cx),
            }
        });
    }
    let rows = table.selected_rows(cx);
    if !rows.is_empty() {
        return copy_rows(table, rows, CopyAs::Rows(RowFormat::Spreadsheet), window, cx);
    }
    if let Some((row, column)) = selected_cell(table) {
        with_whole_rows(table, vec![row], vec![column], window, cx, |_, rows, cx| {
            let value = rows.into_iter().flatten().next().flatten().unwrap_or_default();
            cx.write_to_clipboard(ClipboardItem::new_string(value));
        });
    }
}

pub fn copy_rows(
    table: &mut Table,
    rows: Vec<usize>,
    copy_as: CopyAs,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let columns = match copy_as {
        CopyAs::InList { column } => vec![column],
        CopyAs::Rows(_) => table.delegate().shown_columns().to_vec(),
        CopyAs::Inserts => (0..table.delegate().column_count()).collect(),
    };
    with_whole_rows(table, rows, columns, window, cx, move |table, rows, cx| {
        match text_of(table.delegate(), copy_as, &rows) {
            Ok(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Err(error) => explain(table, format!("{error:#}"), cx),
        }
    });
}

/// As they stand on screen.
fn shown_columns(grid: &Grid) -> Vec<Column> {
    grid.shown_columns().iter().map(|column| grid.columns[*column].clone()).collect()
}

fn text_of(grid: &Grid, copy_as: CopyAs, rows: &[Row]) -> anyhow::Result<String> {
    match copy_as {
        CopyAs::Rows(format) => write_rows(format, &shown_columns(grid), rows),
        CopyAs::InList { column } => {
            // The answer to a query does not know where it came from, so it gets the quotes of standard SQL.
            let engine = grid.source.as_ref().map_or(Engine::Sqlite, |source| source.server.engine());
            let values = rows.iter().flatten().filter_map(Option::as_deref);
            Ok(in_list(engine, &grid.columns[column], values))
        }
        CopyAs::Inserts => {
            let Some(source) = &grid.source else { return Ok(String::new()) };
            let changes = rows.iter().map(|row| Change::Insert {
                cells: row
                    .iter()
                    .cloned()
                    .enumerate()
                    .filter(|(column, _)| grid.editing.is_column_open(*column))
                    .collect(),
            });
            let statements = source.server.statements(&source.table, &changes.collect::<Vec<_>>())?;
            Ok(statements.join(";\n") + ";\n")
        }
    }
}

/// Goes on with values that are never cut. When one cannot be read, it says so and does nothing.
fn with_whole_rows(
    table: &mut Table,
    rows: Vec<usize>,
    columns: Vec<usize>,
    window: &mut Window,
    cx: &mut Context<Table>,
    go_on: impl FnOnce(&mut Table, Vec<Row>, &mut Context<Table>) + 'static,
) {
    editing::finish_cell(table, cx);
    let grid = table.delegate();
    if grid.source.is_none() && grid.rows.is_shortened {
        return explain(
            table,
            tr!("This answer is too large to keep whole. Ask for fewer rows or columns."),
            cx,
        );
    }
    let mut whole_rows = Vec::new();
    let mut missing = Vec::new();
    for row in rows.into_iter().filter(|row| *row < grid.row_count()) {
        let place = grid.editing.changes.place_of(row);
        let mut missing_columns = Vec::new();
        let values = columns.iter().map(|column| {
            // The answer to a query holds all there is.
            let known = match place {
                RowPlace::Stored(row) if grid.source.is_none() => {
                    Some(grid.rows.get(row, *column).map(str::to_owned))
                }
                _ => grid.known_value(place, *column),
            };
            known.unwrap_or_else(|| {
                missing_columns.push(*column);
                None
            })
        });
        let values: Row = values.collect();
        if let (RowPlace::Stored(row), false) = (place, missing_columns.is_empty()) {
            missing.push(MissingValues {
                copied_row: whole_rows.len(),
                stored_row: row,
                columns: missing_columns,
            });
        }
        whole_rows.push(values);
    }
    if missing.is_empty() {
        return go_on(table, whole_rows, cx);
    }
    let wanted = missing.iter().map(|missing| (missing.stored_row, missing.columns.clone())).collect();
    let Some(read) = read_whole_values(grid, wanted, cx) else {
        return explain(
            table,
            tr!("A value is too long to copy it from here. An export has the whole value."),
            cx,
        );
    };
    explain(table, tr!("Reading the whole values"), cx);
    let reading = cx.spawn_in(window, async move |table, cx| {
        let read = read.await;
        _ = table.update(cx, |table, cx| {
            table.delegate_mut().editing.notice = None;
            match read {
                Ok(read) => {
                    for (missing, values) in missing.into_iter().zip(read) {
                        for (column, value) in missing.columns.into_iter().zip(values) {
                            if let Some(place) = columns.iter().position(|copied| *copied == column) {
                                whole_rows[missing.copied_row][place] = value;
                            }
                        }
                    }
                    go_on(table, whole_rows, cx);
                }
                Err(error) => {
                    explain(table, tr!("Nothing was copied: %{error}", error = format!("{error:#}")), cx)
                }
            }
            cx.notify();
        });
    });
    table.delegate_mut().editing.reading = Some(reading);
}

/// Values that the page only holds the start of.
struct MissingValues {
    copied_row: usize,
    stored_row: usize,
    columns: Vec<usize>,
}

/// One value goes into the selected cell, several become new rows.
pub fn paste(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
    let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
    let rows = match read_rows(&text) {
        Ok(rows) => rows,
        Err(error) => return explain(table, format!("{error:#}."), cx),
    };
    let block = table.delegate().cells.block.filter(|block| block.anchor != block.end);
    let value = match block {
        // Empty lines are cells here.
        Some(_) => text.strip_suffix('\n').unwrap_or(&text).trim_end_matches('\r'),
        None => text.trim_end_matches(['\r', '\n']),
    };
    if let (false, Some((row, column))) = (value.contains(['\t', '\r', '\n']), current_cell(table, cx)) {
        let cells = cells_with(table, row, column, cx).into_iter();
        let cells = cells.map(|(row, column)| (row, column, Some(value.to_owned())));
        return editing::fill(table, cells.collect(), window, cx);
    }
    if let Some(block) = block {
        return match block_values(table.delegate(), block, &text) {
            Ok(cells) => editing::fill(table, cells, window, cx),
            Err(reason) => explain(table, reason, cx),
        };
    }
    if rows.is_empty() {
        return;
    }
    let grid = table.delegate();
    if !matches!(grid.editing.access, Some(Access::Editable(_))) {
        let reason =
            grid.editing.read_only_reason().map_or_else(|| tr!("Rows cannot be added here."), str::to_owned);
        return explain(table, reason, cx);
    }
    if !grid.editing.can_add_rows() {
        return explain(table, tr!("Rows cannot be added here."), cx);
    }
    if rows.len() > MAX_PASTED_ROWS {
        let reason = tr!("%{count} rows are too many to paste. Import them from a file.", count = rows.len());
        return explain(table, reason, cx);
    }
    let is_open = |column: usize| grid.editing.is_column_open(column);
    match new_rows(&grid.columns, grid.shown_columns(), is_open, rows) {
        Ok(rows) => editing::show_new_rows(table, rows, window, cx),
        Err(reason) => explain(table, reason, cx),
    }
}

/// The copied cells, repeated where the block is a multiple of them. An empty field becomes NULL where that is accepted.
fn block_values(
    grid: &Grid,
    block: Block,
    text: &str,
) -> Result<Vec<(usize, usize, Option<String>)>, String> {
    let copied = read_cells(text).map_err(|error| format!("{error:#}."))?;
    let columns = columns_of(grid, block);
    let (rows, width) = (block.rows().count(), copied.first().map_or(0, Vec::len));
    let is_even = width > 0 && copied.iter().all(|row| row.len() == width);
    if !is_even || rows % copied.len() != 0 || columns.len() % width != 0 {
        let copied = tr!("%{count} rows and %{width} columns", count = copied.len(), width);
        return Err(tr!(
            "The copied cells are %{copied}, the selected ones %{rows} and %{count}. Nothing was pasted.",
            copied,
            rows,
            count = columns.len()
        ));
    }
    let value_at = |(place, (row, column)): (usize, (usize, usize))| {
        let field = &copied[place / columns.len() % copied.len()][place % columns.len() % width];
        let value = Some(field.clone()).filter(|text| !text.is_empty() || !grid.editing.accepts_null(column));
        (row, column, value)
    };
    Ok(cells_of(grid, block).into_iter().enumerate().map(value_at).collect())
}

/// The columns come from a first line that only holds their names, otherwise the fields go in from the left, as
/// the columns stand on screen. An empty
/// field is left to the server, as in a row that is typed.
fn new_rows(
    columns: &[Column],
    shown: &[usize],
    is_open: impl Fn(usize) -> bool,
    mut rows: Vec<Vec<String>>,
) -> Result<Vec<BTreeMap<usize, Option<String>>>, String> {
    let place_of =
        |name: &String| columns.iter().position(|column| column.name.eq_ignore_ascii_case(name.trim()));
    let named: Option<Vec<usize>> = rows[0].iter().map(place_of).collect();
    let places = match named {
        Some(places) => {
            rows.remove(0);
            places
        }
        None => shown.to_vec(),
    };
    if let Some(row) = rows.iter().find(|row| row.len() > places.len()) {
        return Err(tr!(
            "A pasted row has %{values} values for %{columns} columns.",
            values = row.len(),
            columns = places.len()
        ));
    }
    let rows = rows.into_iter().map(|row| {
        let fields = places.iter().copied().zip(row);
        let filled = fields.filter(|(column, value)| !value.is_empty() && is_open(*column));
        filled.map(|(column, value)| (column, Some(value))).collect()
    });
    Ok(rows.collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Column, new_rows, read_rows};

    #[test]
    fn pasted_fields_find_their_columns() {
        let column = |name: &str| Column { name: name.into(), data_type: String::new(), is_numeric: false };
        let columns = ["id", "name", "total"].map(column);
        let is_open = |column: usize| column != 2;
        let paste = |text: &str| new_rows(&columns, &[0, 1, 2], is_open, read_rows(text).unwrap());
        let value = |text: &str| Some(text.to_owned());
        let expected = [BTreeMap::from([(0, value("7")), (1, value("a"))])];
        assert_eq!(paste("7\ta\t9").unwrap(), expected, "a column that is locked is left out");
        assert_eq!(paste("NAME\tid\na\t7").unwrap(), expected);
        assert_eq!(paste("7").unwrap(), [BTreeMap::from([(0, value("7"))])]);
        assert!(paste("1\t2\t3\t4").is_err());
    }
}
