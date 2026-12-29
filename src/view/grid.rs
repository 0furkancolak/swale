//! Rows under their columns: a table that loads while it scrolls, or the answer to a query.

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, FocusableExt as _, Icon, Sizable as _, StyledExt as _, h_flex,
        input::Input,
        label::Label,
        scroll::ScrollbarMode,
        table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    cell_block::{self, Cell, CellSelection},
    changes::RowPlace,
    editing::{self, Direction, Editing},
    format::{format_count_of, is_code, push_cell, shorten_middle},
    grid_menu::{CellMenu, open_column_menu, open_on_right_click, under_cell},
    rows::{MAX_BYTES, Rows, start_of},
};
use crate::{
    db::{
        self, Engine, MAX_CELL_CHARS, Page, Position, QueryResult, Row, Selection, Server, Sort, Table,
        details::references::Reference,
        edit::{Access, is_cut, row_key},
        sql::name_for,
        words::Words,
    },
    filter::{Condition, Filters, Operator, can_filter_by_column},
    runtime, theme,
    workbench::session::ColumnLayout,
};

const CELL_SIDE: Pixels = px(9.);
const MIN_COLUMN_WIDTH: Pixels = px(32.);
const MAX_COLUMN_WIDTH: Pixels = px(340.);
/// The button for the order, which the table draws at the end of each header.
const SORT_ICON: Pixels = px(16.);
/// In front of the type and of the mark of a key.
const HEADER_GAP: Pixels = px(6.);
const KEY_MARK: Pixels = px(12.);
/// The button that shows the whole of values nobody reads, such as UUIDs.
const WIDTH_BUTTON: Pixels = px(12.);
/// Of such a value: four at the start, the ellipsis and four at the end.
const SHORT_CODE_CHARS: usize = 9;
pub const KEY_CONTEXT: &str = "SwaleGrid";
/// For keys that would otherwise be missing in the text that is being typed.
const NOT_TYPING: &str = "SwaleGrid && !Input";

/// Around the input in a cell, whose own keys would otherwise win.
const CELL_CONTEXT: &str = "SwaleCell";
const CELL_INPUT: &str = "SwaleCell > Input";
/// As deep as the keys of the table itself, which would otherwise win.
const TABLE_INSIDE: &str = "SwaleGrid > DataTable";

actions!(
    swale,
    [
        CopyValue,
        PasteRows,
        SetNull,
        EditCell,
        ShowValue,
        KeepCell,
        CancelCell,
        NextCell,
        PreviousCell,
        FirstRow,
        LastRow,
        FirstColumn,
        LastColumn,
        ExtendUp,
        ExtendDown,
        ExtendLeft,
        ExtendRight
    ]
);

/// The keys with the ⌘ of a Mac, which is Ctrl on other systems.
macro_rules! command {
    ($keys:literal) => {
        if cfg!(target_os = "macos") { concat!("cmd-", $keys) } else { concat!("ctrl-", $keys) }
    };
}
pub(super) use command;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(command!("c"), CopyValue, Some(KEY_CONTEXT)),
        KeyBinding::new(command!("v"), PasteRows, Some(NOT_TYPING)),
        KeyBinding::new("enter", EditCell, Some(KEY_CONTEXT)),
        KeyBinding::new("backspace", SetNull, Some(NOT_TYPING)),
        KeyBinding::new("delete", SetNull, Some(NOT_TYPING)),
        KeyBinding::new("space", ShowValue, Some(NOT_TYPING)),
        KeyBinding::new(command!("up"), FirstRow, Some(NOT_TYPING)),
        KeyBinding::new(command!("down"), LastRow, Some(NOT_TYPING)),
        KeyBinding::new(command!("left"), FirstColumn, Some(NOT_TYPING)),
        KeyBinding::new(command!("right"), LastColumn, Some(NOT_TYPING)),
        KeyBinding::new("shift-up", ExtendUp, Some(TABLE_INSIDE)),
        KeyBinding::new("shift-down", ExtendDown, Some(TABLE_INSIDE)),
        KeyBinding::new("shift-left", ExtendLeft, Some(TABLE_INSIDE)),
        KeyBinding::new("shift-right", ExtendRight, Some(TABLE_INSIDE)),
        KeyBinding::new("enter", KeepCell, Some(CELL_INPUT)),
        KeyBinding::new("escape", CancelCell, Some(CELL_INPUT)),
        KeyBinding::new("tab", NextCell, Some(CELL_INPUT)),
        KeyBinding::new("shift-tab", PreviousCell, Some(CELL_INPUT)),
    ]);
}

pub fn new_grid_state(window: &mut Window, cx: &mut Context<TableState<Grid>>) -> TableState<Grid> {
    cx.subscribe_in(&cx.entity(), window, open_on_right_click).detach();
    cx.subscribe(&cx.entity(), cell_block::on_table_event).detach();
    cx.subscribe(&cx.entity(), |table, _, event, cx| {
        if let TableEvent::ColumnWidthsChanged(widths) = event {
            table.delegate_mut().set_column_widths(widths);
            cx.notify();
        }
    })
    .detach();
    TableState::new(Grid::default(), window, cx)
        .col_selectable(false)
        .cell_selectable(true)
        .multiple(true)
        // Shift and the command key select whole rows, so there is no edge for it on the left.
        .row_header(false)
}

/// Shows another grid from its first row.
pub fn replace_grid(state: &Entity<TableState<Grid>>, grid: Grid, cx: &mut App) {
    state.update(cx, |table, cx| {
        table.clear_selection(cx);
        *table.delegate_mut() = grid;
        table.refresh(cx);
        table.scroll_to_row(0, cx);
        table.scroll_to_col(0, cx);
        cx.notify();
    });
}

/// The row and the column of the selected cell.
pub fn selected_cell(table: &TableState<Grid>) -> Option<(usize, usize)> {
    let (row, place) = table.selected_cell()?;
    Some((row, *table.delegate().shown.get(place)?))
}

/// Does nothing for a column that is hidden.
pub fn select_cell(
    table: &mut TableState<Grid>,
    row: usize,
    column: usize,
    cx: &mut Context<TableState<Grid>>,
) {
    if let Some(place) = place_on_screen(table.delegate(), column) {
        table.set_selected_cell(row, place, cx);
    }
}

/// Selecting a cell does not bring it on screen.
pub fn scroll_to_cell(
    table: &mut TableState<Grid>,
    row: usize,
    column: usize,
    cx: &mut Context<TableState<Grid>>,
) {
    table.scroll_to_row(row, cx);
    if let Some(place) = place_on_screen(table.delegate(), column) {
        table.scroll_to_col(place, cx);
    }
}

fn place_on_screen(grid: &Grid, column: usize) -> Option<usize> {
    grid.shown.iter().position(|shown| *shown == column)
}

/// Shows other columns, or the same ones in another place.
pub fn change_layout(
    table: &mut TableState<Grid>,
    change: impl FnOnce(&mut ColumnLayout),
    cx: &mut Context<TableState<Grid>>,
) {
    editing::finish_cell(table, cx);
    let grid = table.delegate_mut();
    let mut layout = grid.layout.clone();
    change(&mut layout);
    grid.set_layout(layout);
    // The selected place now holds another column.
    table.clear_selection(cx);
    table.refresh(cx);
    cx.notify();
}

fn in_order(columns: &[db::Column], layout: &ColumnLayout) -> Vec<usize> {
    let mut places: Vec<usize> = (0..columns.len()).collect();
    places.sort_by_key(|column| {
        let name = &columns[*column].name;
        layout.order.iter().position(|ordered| ordered == name).unwrap_or(usize::MAX)
    });
    places
}

/// The columns to show from the left: first the pinned ones, without the hidden ones.
fn arrange(columns: &[db::Column], layout: &ColumnLayout) -> Vec<usize> {
    let mut shown = in_order(columns, layout);
    shown.retain(|column| !layout.hidden.contains(&columns[*column].name));
    shown.sort_by_key(|column| !layout.pinned.contains(&columns[*column].name));
    // The table changed, and only columns that were hidden are left.
    if shown.is_empty() { (0..columns.len()).collect() } else { shown }
}

/// `next` is the column that is now to the right of the moved one. The hidden ones keep their places.
fn order_after_move(
    columns: &[db::Column],
    layout: &ColumnLayout,
    moved: usize,
    next: Option<usize>,
) -> Vec<String> {
    let mut order = in_order(columns, layout);
    order.retain(|column| *column != moved);
    let place = next.and_then(|next| order.iter().position(|column| *column == next));
    order.insert(place.unwrap_or(order.len()), moved);
    order.into_iter().map(|column| columns[column].name.clone()).collect()
}

#[derive(Clone)]
pub struct Source {
    pub server: Arc<Server>,
    pub table: Table,
}

/// What an export writes.
pub enum Exported {
    /// Read again from the server, so every row is in it.
    Table { server: Arc<Server>, table: Table, selection: Selection },
    /// Only the rows that are here, because running the query again could give others.
    Answer(QueryResult),
}

/// The person wants to see the row that a foreign key points to.
#[derive(Clone, Debug)]
pub struct OpenReference {
    pub schema: String,
    pub table: String,
    pub filter: String,
}

impl EventEmitter<OpenReference> for TableState<Grid> {}

/// A statement for the editor, where the person finishes and runs it. For every row that the filter leaves.
#[derive(Clone, Debug)]
pub struct WriteStatement(pub String);

impl EventEmitter<WriteStatement> for TableState<Grid> {}

/// The person wants to see only the rows like this one.
#[derive(Clone, Debug)]
pub struct FilterBy(pub Condition);

impl EventEmitter<FilterBy> for TableState<Grid> {}

struct Loading {
    is_first_page: bool,
    _task: Task<()>,
}

/// Tells a view of its own whether the rows are still the ones it drew.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    /// How often the rows were read anew or saved.
    pub replaced: usize,
    rows: usize,
    has_next_page: bool,
}

/// What a cell shows.
enum CellText<'a> {
    Value(&'a str),
    Null,
    /// Not filled in yet, in a new row.
    Missing(&'static str),
}

/// The two widths of a column that holds codes such as UUIDs.
struct CodeColumn {
    short: Pixels,
    whole: Pixels,
}

#[derive(Default)]
pub struct Grid {
    pub columns: Vec<db::Column>,
    column_widths: Vec<Pixels>,
    /// None for columns that people read.
    code_columns: Vec<Option<CodeColumn>>,
    /// Of the letters in the cells.
    character_width: Pixels,
    /// The columns on screen from the left, by their place in `columns`. The table only knows the places in here.
    shown: Vec<usize>,
    layout: ColumnLayout,
    /// By name, and only the ones that the person changed.
    pub chosen_widths: BTreeMap<String, f32>,
    /// As the server has them, without the pending changes.
    pub rows: Rows,
    /// None for the answer to a query, which is all there is.
    pub source: Option<Source>,
    /// Empty until they are read, which happens after the rows are here.
    pub references: Vec<Reference>,
    selection: Selection,
    /// The columns that decide where the server stores a row. Only for engines that keep such rows together.
    pub partition_key: Vec<usize>,
    replaced: usize,
    /// What `selection.filter` was made from.
    pub filters: Filters,
    /// None when the last page is loaded.
    next: Option<Position>,
    loading: Option<Loading>,
    pub error: Option<String>,
    /// The server had more rows than the answer to a query holds.
    is_partial_answer: bool,
    pub editing: Editing,
    pub cell_menu: Option<CellMenu>,
    pub cells: CellSelection,
}

impl Grid {
    pub fn of_table(server: Arc<Server>, table: Table, access: Access, first_page: Page, cx: &App) -> Self {
        let mut grid = Self::with_rows(table.columns.clone(), &first_page.rows);
        grid.next = first_page.next;
        grid.source = Some(Source { server, table });
        grid.editing.access = Some(access);
        grid.fit_columns(cx);
        grid
    }

    pub fn of_result(result: QueryResult, cx: &App) -> Self {
        let mut grid = Self::with_rows(result.columns, &result.rows);
        grid.rows.shrink();
        grid.is_partial_answer = result.is_cut;
        grid.fit_columns(cx);
        grid
    }

    fn with_rows(columns: Vec<db::Column>, rows: &[db::Row]) -> Self {
        let mut grid = Self { rows: Rows::new(columns.len()), columns, ..Self::default() };
        rows.iter().for_each(|row| grid.rows.push(row));
        grid.shown = (0..grid.columns.len()).collect();
        grid
    }

    /// With the new rows that are not saved yet.
    pub fn row_count(&self) -> usize {
        self.editing.changes.added_count() + self.rows.len()
    }

    pub fn version(&self) -> Version {
        let has_next_page = self.has_next_page();
        Version { replaced: self.replaced, rows: self.row_count(), has_next_page }
    }

    /// After the rows were read anew or saved.
    pub fn note_replaced_rows(&mut self) {
        self.replaced += 1;
    }

    pub fn has_next_page(&self) -> bool {
        self.next.is_some()
    }

    /// More of an answer that came in parts.
    pub fn add_rows(&mut self, rows: &[Row]) {
        rows.iter().for_each(|row| self.rows.push(row));
    }

    pub fn words(&self) -> Words {
        self.source.as_ref().map_or(Words::ROWS, |source| source.server.engine().rows_are_called())
    }

    pub fn column_count(&self) -> usize {
        self.columns.len()
    }

    fn cell_text(&self, row: usize, column: usize) -> CellText<'_> {
        let value = match self.editing.changes.place_of(row) {
            RowPlace::New(row) => match self.editing.changes.new_cell(row, column) {
                Some(value) => value.as_deref(),
                None => return self.editing.missing_text(column).map_or(CellText::Null, CellText::Missing),
            },
            RowPlace::Stored(row) => match self.editing.changes.edited_cell(row, column) {
                Some(cell) => cell.value.as_deref(),
                None => self.rows.get(row, column),
            },
        };
        value.map_or(CellText::Null, CellText::Value)
    }

    /// The value as text, with a sign when the page only holds its start. Empty for NULL.
    pub fn text(&self, row: usize, column: usize) -> String {
        let CellText::Value(value) = self.cell_text(row, column) else { return String::new() };
        let is_stored = matches!(self.editing.changes.place_of(row), RowPlace::Stored(_));
        if self.source.is_some() && is_stored && is_cut(value) && !self.is_edited(row, column) {
            format!("{}…", start_of(value, MAX_CELL_CHARS))
        } else {
            value.to_owned()
        }
    }

    /// What stands in for a value that is not there.
    pub fn stand_in(&self, row: usize, column: usize) -> Option<String> {
        match self.cell_text(row, column) {
            CellText::Value(_) => None,
            CellText::Null => Some("NULL".to_owned()),
            CellText::Missing(text) => Some(tr!(text)),
        }
    }

    pub fn is_edited(&self, row: usize, column: usize) -> bool {
        match self.editing.changes.place_of(row) {
            RowPlace::New(_) => false,
            RowPlace::Stored(row) => self.editing.changes.edited_cell(row, column).is_some(),
        }
    }

    /// Where the value of this cell leads. None without a foreign key, and when a part of the key is NULL or cut.
    pub fn reference_at(&self, row: usize, column: usize) -> Option<OpenReference> {
        let engine = self.source.as_ref()?.server.engine();
        let name = self.column_name(column);
        let whole_value = |name: &str| {
            let column = self.columns.iter().position(|column| column.name == name)?;
            match self.cell_text(row, column) {
                CellText::Value(value) if !is_cut(value) => Some(value),
                _ => None,
            }
        };
        self.references.iter().find_map(|reference| {
            if !reference.columns.iter().any(|column| column.name == name) {
                return None;
            }
            let values = reference.columns.iter().map(|column| whole_value(&column.name));
            let values = values.collect::<Option<Vec<_>>>()?;
            Some(OpenReference {
                schema: reference.schema.clone(),
                table: reference.table.clone(),
                filter: reference.filter(engine, &values),
            })
        })
    }

    /// None for a value that is cut or not saved, and where rows cannot be filtered by a column.
    pub fn filter_for(&self, row: usize, column: usize) -> Option<FilterBy> {
        let engine = self.source.as_ref()?.server.engine();
        if !can_filter_by_column(engine) || self.is_edited(row, column) {
            return None;
        }
        let RowPlace::Stored(row) = self.editing.changes.place_of(row) else { return None };
        let (operator, value) = match self.rows.get(row, column) {
            None => (Operator::IsNull, String::new()),
            Some(value) if is_cut(value) => return None,
            Some(value) => (Operator::Is, value.to_owned()),
        };
        Some(FilterBy(Condition { column: self.column_name(column).to_owned(), operator, value }))
    }

    /// Fails when this holds less than the server gave.
    /// An UPDATE of one column, or a DELETE, for all rows of the table that the filter leaves, also the ones that are
    /// not loaded. None where rows cannot be changed.
    pub fn statement_for_all(&self, column: Option<usize>) -> Option<String> {
        let source = self.source.as_ref()?;
        let engine = source.server.engine();
        // A mutation of ClickHouse is no simple UPDATE.
        if !matches!(engine, Engine::Postgres | Engine::MySql | Engine::Sqlite)
            || !self.editing.can_add_rows()
        {
            return None;
        }
        let relation = &source.table.relation;
        let name = format!("{}.{}", name_for(engine, &relation.schema), name_for(engine, &relation.name));
        let start = match column {
            Some(column) if !self.editing.is_column_open(column) => return None,
            Some(column) => format!("UPDATE {name}\nSET {} = ''", name_for(engine, self.column_name(column))),
            None => format!("DELETE FROM {name}"),
        };
        // The one that the rows on screen were read with.
        let filter = &self.selection.filter;
        Some(if filter.trim().is_empty() { start } else { format!("{start}\nWHERE {filter}") })
    }

    pub fn exported(&self) -> anyhow::Result<Exported> {
        if let Some(Source { server, table }) = self.source.clone() {
            return Ok(Exported::Table { server, table, selection: self.selection.clone() });
        }
        if self.rows.is_shortened {
            anyhow::bail!(said!("This answer is too large to keep whole. Ask for fewer rows or columns"));
        }
        Ok(Exported::Answer(QueryResult {
            columns: self.columns.clone(),
            rows: (0..self.rows.len()).map(|row| self.rows.row(row)).collect(),
            is_cut: self.is_partial_answer,
        }))
    }

    pub fn column_name(&self, column: usize) -> &str {
        &self.columns[column].name
    }

    pub fn status(&self) -> String {
        if self.is_full() {
            return tr!(
                "First %{rows}. A filter reaches the rest.",
                rows = format_count_of(self.words(), self.rows.len(), false, None)
            );
        }
        // The server's estimate is for the whole table.
        let has_filter = !self.selection.filter.is_empty();
        let source = self.source.as_ref().filter(|_| !has_filter);
        let estimate = source.and_then(|source| source.table.relation.estimated_rows);
        format_count_of(self.words(), self.rows.len(), self.next.is_some(), estimate)
    }

    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Whether the rows on screen are about to be replaced.
    pub fn is_reloading(&self) -> bool {
        self.loading.as_ref().is_some_and(|loading| loading.is_first_page)
    }

    /// Deleted and moved rows shift the ones after them, so a place that is counted in rows no longer fits.
    pub fn read_again_before_next_page(&mut self, shifted_rows: usize) {
        self.loading = None;
        if let Some(Position::Offset(offset)) = &mut self.next {
            *offset = offset.saturating_sub(shifted_rows);
        }
    }

    fn is_full(&self) -> bool {
        self.next.is_some() && self.rows.bytes() >= MAX_BYTES
    }

    pub fn selection(&self) -> &Selection {
        &self.selection
    }

    /// As it was left, for rows that were already read that way.
    pub fn restore(
        &mut self,
        selection: Selection,
        filters: Filters,
        chosen_widths: BTreeMap<String, f32>,
        layout: ColumnLayout,
    ) {
        self.set_layout(layout);
        self.selection = selection;
        self.filters = filters;
        for (column, width) in self.columns.iter().zip(&mut self.column_widths) {
            if let Some(chosen) = chosen_widths.get(&column.name) {
                *width = px(*chosen);
            }
        }
        self.chosen_widths = chosen_widths;
    }

    /// The person dragged the edge of a column.
    pub fn set_column_widths(&mut self, widths: &[Pixels]) {
        for (column, new_width) in self.shown.iter().zip(widths) {
            if self.column_widths[*column] != *new_width {
                self.column_widths[*column] = *new_width;
                self.chosen_widths.insert(self.columns[*column].name.clone(), f32::from(*new_width));
            }
        }
    }

    pub fn shown_columns(&self) -> &[usize] {
        &self.shown
    }

    pub fn layout(&self) -> &ColumnLayout {
        &self.layout
    }

    fn set_layout(&mut self, layout: ColumnLayout) {
        self.shown = arrange(&self.columns, &layout);
        self.layout = layout;
    }

    pub fn set_filters(&mut self, filters: Filters, cx: &mut Context<TableState<Self>>) {
        let Some(source) = &self.source else { return };
        match filters.text(source.server.engine(), &source.table.columns) {
            Ok(text) => {
                self.selection.filter = text;
                self.filters = filters;
                self.load(Position::Start, cx);
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    pub fn reload(&mut self, cx: &mut Context<TableState<Self>>) {
        self.load(Position::Start, cx);
    }

    /// After an error, picks up where loading stopped.
    pub fn load_next_page(&mut self, cx: &mut Context<TableState<Self>>) {
        if let Some(position) = self.next.clone() {
            self.load(position, cx);
        }
    }

    /// After an error the person decides when to try again.
    pub fn can_load_more(&self) -> bool {
        let is_busy = self.is_loading() || self.editing.is_saving();
        self.next.is_some() && !is_busy && self.error.is_none() && !self.is_full()
    }

    /// Why there is nothing to see.
    pub fn empty_hint(&self) -> Option<String> {
        if self.columns.is_empty() {
            return None;
        }
        let many = tr!(self.words().many);
        Some(if self.selection.filter.is_empty() {
            tr!("No %{many}", many)
        } else {
            tr!("No %{many} match the filter", many)
        })
    }

    /// Whether this is the first of the rows that the server stores together. False without a partition key.
    fn starts_partition(&self, row: usize) -> bool {
        row > 0 && self.partition_key.iter().any(|column| !self.repeats_row_above(row, *column))
    }

    /// Whether every column of the partition key up to this one says the same as in the row above.
    fn repeats_row_above(&self, row: usize, column: usize) -> bool {
        let (RowPlace::Stored(stored), Some(above)) =
            (self.editing.changes.place_of(row), row.checked_sub(1))
        else {
            return false;
        };
        let RowPlace::Stored(above) = self.editing.changes.place_of(above) else { return false };
        let parts = self.partition_key.iter().take_while(|part| **part != column).chain([&column]);
        parts.into_iter().all(|part| self.rows.get(stored, *part) == self.rows.get(above, *part))
    }

    /// What part of the key a column is, where that decides how rows are stored.
    fn key_mark(&self, column: usize) -> Option<(IconName, String)> {
        if self.partition_key.is_empty() {
            return None;
        }
        if self.partition_key.contains(&column) {
            return Some((IconName::Key, tr!("Partition key: decides where a row is stored")));
        }
        let key = &self.source.as_ref()?.table.key;
        let is_in_key = key.iter().any(|part| part.name == self.columns[column].name);
        is_in_key.then_some((IconName::ListOrdered, tr!("Clustering key: the order inside a partition")))
    }

    /// Replaces a page that is still loading.
    fn load(&mut self, position: Position, cx: &mut Context<TableState<Self>>) {
        let Some(source) = self.source.clone() else { return };
        let selection = self.selection.clone();
        let is_first_page = matches!(position, Position::Start);
        self.error = None;
        if is_first_page {
            // The caller asked before pending changes are lost.
            self.editing.forget_rows();
        }
        let page =
            runtime::spawn(cx, async move { source.server.page(&source.table, &selection, &position).await });
        let task = cx.spawn(async move |table, cx| {
            let page = page.await;
            _ = table.update(cx, |table, cx| {
                if is_first_page && page.is_ok() {
                    table.clear_selection(cx);
                    table.scroll_to_row(0, cx);
                    let grid = table.delegate_mut();
                    grid.rows = Rows::new(grid.columns.len());
                    grid.editing.has_saved = false;
                    grid.note_replaced_rows();
                }
                table.delegate_mut().finish_loading(page);
                cx.notify();
            });
        });
        self.loading = Some(Loading { is_first_page, _task: task });
        cx.notify();
    }

    fn finish_loading(&mut self, page: anyhow::Result<Page>) {
        self.loading = None;
        match page {
            Ok(page) => {
                self.next = page.next;
                let known_keys = if self.editing.has_saved { self.keys_on_screen() } else { HashSet::new() };
                for row in &page.rows {
                    let key = self.key_of(row);
                    if key.is_none_or(|key| !known_keys.contains(&key)) {
                        self.rows.push(row);
                    }
                }
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    fn key_of(&self, row: &Row) -> Option<Vec<String>> {
        row_key(&self.source.as_ref()?.table, row).ok()
    }

    fn keys_on_screen(&self) -> HashSet<Vec<String>> {
        (0..self.rows.len()).filter_map(|row| self.key_of(&self.rows.row(row))).collect()
    }

    /// Just wide enough for the name and the rows of the first page. The type of a column gets no room of its own.
    fn fit_columns(&mut self, cx: &App) {
        self.character_width = character_width(cx);
        self.code_columns = (0..self.columns.len()).map(|_| None).collect();
        let widths = (0..self.columns.len()).map(|index| {
            let longest_value = (0..self.rows.len())
                .map(|row| self.rows.get(row, index).map_or("NULL".len(), |value| value.chars().count()))
                .max()
                .unwrap_or(0);
            self.width_for(index, longest_value.min(MAX_CELL_CHARS))
        });
        self.column_widths = widths.collect();
        for index in 0..self.columns.len() {
            if self.holds_codes(index) {
                self.shorten_codes(index);
            }
        }
    }

    fn width_for(&self, column: usize, characters: usize) -> Pixels {
        let content = self.character_width * characters as f32;
        let width = content.max(self.header_width(column)) + CELL_SIDE * 2.;
        // Whole pixels, so that rounding never cuts the last letter.
        width.ceil().clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH)
    }

    /// Whether most values are such as nobody reads. An answer with nothing else is there for them.
    fn holds_codes(&self, column: usize) -> bool {
        if self.columns.len() == 1 || self.columns[column].is_numeric {
            return false;
        }
        let values = || (0..self.rows.len()).filter_map(|row| self.rows.get(row, column));
        values().filter(|value| is_code(value)).count() * 2 > values().count()
    }

    fn shorten_codes(&mut self, column: usize) {
        let whole = self.column_widths[column];
        // The header of such a column has one button more.
        self.code_columns[column] = Some(CodeColumn { short: whole, whole });
        let short = self.width_for(column, SHORT_CODE_CHARS);
        if short < whole {
            self.code_columns[column] = Some(CodeColumn { short, whole });
            self.column_widths[column] = short;
        } else {
            self.code_columns[column] = None;
        }
    }

    fn shows_whole_codes(&self, column: usize) -> bool {
        self.code_columns[column].as_ref().is_some_and(|code| self.column_widths[column] >= code.whole)
    }

    fn toggle_codes(&mut self, column: usize) {
        let shows_whole = self.shows_whole_codes(column);
        let Some(code) = &self.code_columns[column] else { return };
        let name = &self.columns[column].name;
        if shows_whole {
            self.column_widths[column] = code.short;
            self.chosen_widths.remove(name);
        } else {
            self.column_widths[column] = code.whole;
            self.chosen_widths.insert(name.clone(), f32::from(code.whole));
        }
    }

    /// How much of a code is shown. None for columns that people read.
    fn code_chars(&self, column: usize) -> Option<usize> {
        let code = self.code_columns[column].as_ref()?;
        let width = self.column_widths[column];
        // A little more than none, because the division can end just under a whole number.
        let room = ((width - CELL_SIDE * 2.) / self.character_width + 0.01).max(0.) as usize;
        // A long name makes room that would only show more of what nobody reads.
        Some(if width <= code.short { room.min(SHORT_CODE_CHARS) } else { room })
    }

    /// What the header needs without the type.
    fn header_width(&self, column: usize) -> Pixels {
        let name = &self.columns[column].name;
        let has_mark = self.source.as_ref().is_some_and(|source| {
            // `key_mark` shows it once the partition key is read.
            source.server.engine() == Engine::Cassandra
                && source.table.key.iter().any(|key| key.name == *name)
        });
        let mark = if has_mark { HEADER_GAP + KEY_MARK } else { px(0.) };
        let button = if self.code_columns[column].is_some() { HEADER_GAP + WIDTH_BUTTON } else { px(0.) };
        self.character_width * name.chars().count() as f32 + mark + button + SORT_ICON
    }

    fn has_room_for_type(&self, column: usize) -> bool {
        let data_type = self.character_width * self.columns[column].data_type.chars().count() as f32;
        let needed = self.header_width(column) + HEADER_GAP + data_type + CELL_SIDE * 2.;
        needed <= self.column_widths[column]
    }

    fn render_cell_editor(
        &self,
        row: usize,
        column: usize,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<impl IntoElement + use<>> {
        let editor = self.editing.cell_editor.as_ref()?;
        let place = self.editing.changes.place_of(row);
        if (editor.place, editor.column) != (place, column) {
            return None;
        }
        let dates = editor.dates.as_ref().map(|open| under_cell(open.chooser.clone()));
        let row_count = (editor.row_count() > 1).then(|| {
            let row_count = Label::new(format!("{} {}", editor.row_count(), tr!(self.words().many)));
            let row_count = row_count.id("edited-rows").text_xs().text_color(cx.theme().muted_foreground);
            div().flex_shrink_0().pl_1().child(row_count)
        });
        let input = Input::new(&editor.input)
            .id("cell-input")
            .aria_label(self.columns[column].name.clone())
            .appearance(false)
            .xsmall()
            .p_0()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            // Numbers stay on the right while they are typed.
            .when(self.columns[column].is_numeric, |this| this.text_right());
        let editor = div()
            .size_full()
            .flex()
            .items_center()
            .key_context(CELL_CONTEXT)
            // The table would select the cell under the input and take the focus.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|table, _: &KeepCell, window, cx| {
                editing::finish_cell(table, cx);
                table.focus_handle(cx).focus(window, cx);
            }))
            .on_action(
                cx.listener(|table, _: &CancelCell, window, cx| editing::cancel_cell(table, window, cx)),
            )
            .on_action(cx.listener(|table, _: &NextCell, window, cx| {
                editing::move_on(table, Direction::Forward, window, cx);
            }))
            .on_action(cx.listener(|table, _: &PreviousCell, window, cx| {
                editing::move_on(table, Direction::Backward, window, cx);
            }))
            .child(cell_background(cx.theme().popover).border_1().border_color(cx.theme().ring))
            .child(input)
            .children(row_count)
            .children(dates);
        Some(editor)
    }
}

impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.shown.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.row_count()
    }

    fn column(&self, place: usize, _: &App) -> Column {
        let index = self.shown[place];
        let info = &self.columns[index];
        let column = Column::new(index.to_string(), info.name.clone())
            .width(self.column_widths[index])
            .paddings(Edges { left: CELL_SIDE, right: CELL_SIDE, ..Edges::default() });
        let column = if info.is_numeric { column.text_right() } else { column };
        let column = if self.layout.pinned.contains(&info.name) { column.fixed_left() } else { column };
        let can_sort = self.source.as_ref().is_some_and(|source| source.server.engine().can_sort());
        if !can_sort {
            return column;
        }
        match self.selection.sort.as_ref().filter(|sort| sort.column == info.name) {
            Some(Sort { descending: true, .. }) => column.descending(),
            Some(_) => column.ascending(),
            None => column.sortable(),
        }
    }

    fn perform_sort(
        &mut self,
        place: usize,
        sort: ColumnSort,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let column = self.columns[self.shown[place]].name.clone();
        let sort = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some(Sort { column, descending: false }),
            ColumnSort::Descending => Some(Sort { column, descending: true }),
        };
        if !self.editing.has_changes(cx) {
            self.selection.sort = sort;
            return self.reload(cx);
        }
        let table = cx.entity();
        // The header already shows the new order, which only holds once the person agreed.
        cx.defer(move |cx| table.update(cx, |table, cx| table.refresh(cx)));
        let table = cx.entity();
        editing::ask_to_discard(table.clone(), window, cx, move |_, cx| {
            let sort = sort.clone();
            table.update(cx, |table, cx| {
                table.delegate_mut().selection.sort = sort;
                table.delegate_mut().reload(cx);
                table.refresh(cx);
            });
        });
    }

    fn render_tr(&mut self, row: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> Stateful<Div> {
        let place = self.editing.changes.place_of(row);
        let is_new = matches!(place, RowPlace::New(_));
        div()
            .id(("row", row))
            .when(is_new, |this| this.bg(cx.theme().foreground.opacity(0.06)))
            .when(self.editing.changes.is_deleted(place), |this| this.bg(cx.theme().danger.opacity(0.07)))
    }

    fn render_th(
        &mut self,
        place: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let index = self.shown[place];
        let info = &self.columns[index];
        h_flex()
            .size_full()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, _, window, cx| {
                    cx.stop_propagation();
                    open_column_menu(table, index, window, cx);
                }),
            )
            .min_w_0()
            .gap(HEADER_GAP)
            .text_xs()
            .when(info.is_numeric, |this| this.justify_end())
            .child(div().truncate().font_medium().text_color(cx.theme().foreground).child(info.name.clone()))
            .when(self.has_room_for_type(index), |this| {
                this.child(div().flex_shrink_0().child(info.data_type.clone()))
            })
            .children(self.key_mark(index).map(|(icon, meaning)| {
                div()
                    .id(("key-mark", index))
                    .flex_shrink_0()
                    .child(Icon::new(icon).with_size(KEY_MARK))
                    .tooltip(move |window, cx| Tooltip::new(meaning.clone()).build(window, cx))
            }))
            .when(self.code_columns[index].is_some(), |this| {
                let (icon, label) = if self.shows_whole_codes(index) {
                    (IconName::ChevronsRightLeft, tr!("Shorten the values"))
                } else {
                    (IconName::ChevronsLeftRight, tr!("Show the whole values"))
                };
                this.child(
                    div()
                        .id(("whole-values", index))
                        .test_support()
                        .role(Role::Button)
                        .aria_label(label.clone())
                        .flex_shrink_0()
                        .cursor_pointer()
                        .child(Icon::new(icon).with_size(WIDTH_BUTTON))
                        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                        .on_click(cx.listener(move |table, _, _, cx| {
                            cx.stop_propagation();
                            table.delegate_mut().toggle_codes(index);
                            table.refresh(cx);
                            cx.notify();
                        })),
                )
            })
    }

    fn render_td(
        &mut self,
        row: usize,
        place: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = self.shown[place];
        if let Some(editor) = self.render_cell_editor(row, column, cx) {
            return editor.into_any_element();
        }
        let muted = cx.theme().muted_foreground;
        let place_of_row = self.editing.changes.place_of(row);
        let is_deleted = self.editing.changes.is_deleted(place_of_row);
        let on_screen = Cell { row, column: place };
        // While someone types, only the cells that get the text.
        let is_marked = match &self.editing.cell_editor {
            Some(editor) => editor.changes(place_of_row, column),
            None => self.cells.block.is_some_and(|block| block.contains(on_screen)),
        };
        let reference = self.reference_at(row, column);
        let is_number = self.columns[column].is_numeric;
        let is_repeated = self.partition_key.contains(&column) && self.repeats_row_above(row, column);
        let edge = self
            .starts_partition(row)
            .then(|| cell_background(transparent_black()).border_t_1().border_color(muted));
        let text = div().flex_1().min_w_0().truncate();
        let text = match self.cell_text(row, column) {
            CellText::Value(value) => {
                let mut line = String::new();
                push_cell(&mut line, value);
                if let Some(characters) = self.code_chars(column) {
                    line = shorten_middle(&line, characters);
                }
                text.when(is_number, |this| this.text_color(theme::number()))
                    .when(reference.is_some(), |this| this.text_color(cx.theme().link))
                    .when(is_repeated, |this| this.text_color(theme::faint()))
                    .child(line)
            }
            CellText::Null => text.text_color(muted.opacity(0.6)).child("NULL"),
            CellText::Missing(hint) => text.text_color(muted.opacity(0.6)).child(tr!(hint)),
        };
        h_flex()
            .size_full()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .children(edge)
            .when(is_marked, |this| this.child(cell_background(cx.theme().ring.opacity(0.18))))
            .when(self.is_edited(row, column) && !is_deleted, |this| {
                let tint = cell_background(theme::number().opacity(0.14));
                this.child(tint.border_1().border_color(theme::number().opacity(0.45)))
            })
            .children(self.cell_menu.as_ref().and_then(|menu| menu.render_under(place_of_row, column)))
            .child(text.when(is_deleted, |this| this.text_color(muted).line_through()))
            .child(
                cell_background(transparent_black())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |table, event: &MouseDownEvent, _, cx| {
                            if event.modifiers.secondary(cx) {
                                match &reference {
                                    Some(reference) => cx.emit(reference.clone()),
                                    None => {
                                        editing::toggle_row(table, row, cx);
                                        cell_block::remember_click(table, row, column);
                                    }
                                }
                            } else if event.modifiers.shift {
                                editing::select_rows_to(table, row, cx);
                                cell_block::remember_click(table, row, column);
                            } else if !cell_block::press(table, on_screen, cx) {
                                return;
                            }
                            // The table would select the cell.
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_move(cx.listener(move |table, event, window, cx| {
                        cell_block::drag(table, on_screen, event, window, cx);
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |table, _, window, cx| {
                            cell_block::release(table, on_screen, window, cx);
                        }),
                    ),
            )
            .into_any_element()
    }

    fn move_column(&mut self, from: usize, to: usize, _: &mut Window, _: &mut Context<TableState<Self>>) {
        let moved = self.shown.remove(from);
        self.shown.insert(to, moved);
        let next = self.shown.get(to + 1).copied();
        self.layout.order = order_after_move(&self.columns, &self.layout, moved, next);
    }

    fn cell_label(&self, row: usize, place: usize, _: &App) -> Option<SharedString> {
        Some(match self.cell_text(row, *self.shown.get(place)?) {
            CellText::Value(value) => start_of(value, MAX_CELL_CHARS).to_owned().into(),
            CellText::Null => "NULL".into(),
            CellText::Missing(hint) => tr!(hint).into(),
        })
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let hint = self.empty_hint();
        h_flex().size_full().justify_center().text_sm().text_color(cx.theme().muted_foreground).children(hint)
    }

    fn has_more(&self, _: &App) -> bool {
        self.can_load_more()
    }

    fn load_more_threshold(&self) -> usize {
        100
    }

    fn load_more(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) {
        self.load_next_page(cx);
    }
}

/// Of the font in the cells, which gives every letter the same width.
fn character_width(cx: &App) -> Pixels {
    let theme = cx.theme();
    // What `text_xs` makes of it.
    let size = theme.font_size * 0.75;
    let font = cx.text_system().resolve_font(&font(theme.mono_font_family.clone()));
    cx.text_system().ch_advance(font, size).unwrap_or(size * 0.6)
}

/// Reaches over the space at both sides of a cell.
fn cell_background(color: Hsla) -> Div {
    div().absolute().top_0().bottom_0().left(-CELL_SIDE).right(-CELL_SIDE).bg(color)
}

pub fn data_table(grid: &Entity<TableState<Grid>>, cx: &App) -> DataTable<Grid> {
    // The outline of the selected cell already shows where the keys go.
    let shows_ring = grid.read(cx).selected_cell().is_none();
    DataTable::new(grid)
        .bordered(false)
        .with_size(super::grid_size(cx))
        .focus_ring(shows_ring)
        // A mouse without a sideways wheel needs the bar to reach the other columns.
        .scrollbar_mode(ScrollbarMode::Always)
}

#[cfg(test)]
mod tests {
    use super::{ColumnLayout, arrange, db, order_after_move};

    #[test]
    fn columns_stay_where_the_person_put_them() {
        let column =
            |name: &str| db::Column { name: name.into(), data_type: String::new(), is_numeric: false };
        let columns = ["id", "city", "note", "total"].map(column);
        let mut layout = ColumnLayout::default();
        assert_eq!(arrange(&columns, &layout), [0, 1, 2, 3]);
        layout.hidden.insert("city".into());
        // `total` was dragged before `note`, with the hidden column between the two and `id`.
        layout.order = order_after_move(&columns, &layout, 3, Some(2));
        assert_eq!(layout.order, ["id", "city", "total", "note"]);
        layout.pinned.insert("note".into());
        assert_eq!(arrange(&columns, &layout), [2, 0, 3]);
        layout.hidden.clear();
        layout.pinned.clear();
        assert_eq!(arrange(&columns, &layout), [0, 1, 3, 2]);
        // Another program added a column and removed the others.
        layout.hidden.insert("id".into());
        assert_eq!(arrange(&[column("id")], &layout), [0]);
        assert_eq!(arrange(&["new", "note"].map(column), &layout), [1, 0]);
    }
}
