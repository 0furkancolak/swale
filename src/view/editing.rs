//! Changing the rows of a table: in the cell, in a larger editor, and by adding and deleting whole rows. Nothing
//! reaches the server before the person confirmed it.

use std::collections::HashSet;

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::ButtonVariant,
        dialog::DialogButtonProps,
        input::{InputEvent, InputState},
        label::Label,
        menu::{PopupMenu, PopupMenuItem},
        table::TableState,
    },
    *,
};

use super::{
    approval,
    cell_block::{current_cell, rows_with},
    changes::{EditedCell, History, NewRow, RowPlace, rows_after_saving},
    date_chooser::{DateChooser, DateEvent, DateShape},
    format::format_changes,
    grid::{Grid, Source, scroll_to_cell, select_cell, selected_cell},
    grid_menu::{MenuPlace, open_date_chooser, open_menu},
    value_editor,
};
use crate::{
    db::{
        Column, Row,
        edit::{Access, Change, ColumnRules, is_cut, row_key},
    },
    guard::{self, Approval, Author},
    runtime,
    undo::{self, Loss, Outlook},
};

type Table = TableState<Grid>;

#[derive(Default)]
pub struct Editing {
    /// None for the answer to a query.
    pub access: Option<Access>,
    pub changes: History,
    pub cell_editor: Option<CellEditor>,
    /// Whole values on their way from the server. A new wish replaces the one before.
    pub reading: Option<Task<()>>,
    saving: Option<Task<()>>,
    /// Rows moved or appeared since the first page, so later pages can repeat what is on screen.
    pub has_saved: bool,
    pub notice: Option<SharedString>,
    /// The record of what was saved last. It can be undone as long as the notice is there.
    pub undo_id: Option<String>,
    pub error: Option<SharedString>,
    /// Why the old rows could not be kept in the last attempt.
    known_loss: Option<Loss>,
}

/// The one cell that is being typed in.
pub struct CellEditor {
    pub place: RowPlace,
    pub column: usize,
    pub input: Entity<InputState>,
    /// Under a cell that holds a date.
    pub dates: Option<OpenDates>,
    /// Every row that gets the text, with the value that the server has there.
    cells: Vec<(RowPlace, Option<String>)>,
    /// What to say about the cells that stay as they are.
    left_out: Option<String>,
    /// The whole rows that were selected.
    selected_rows: Vec<usize>,
    initial_text: SharedString,
    was_typed_in: bool,
    _blurred: Subscription,
}

pub struct OpenDates {
    pub chooser: Entity<DateChooser>,
    _events: Subscription,
}

impl CellEditor {
    fn is_changed(&self, cx: &App) -> bool {
        // The other rows can hold something else than the one that is shown.
        let is_for_others = self.was_typed_in && self.cells.len() > 1;
        is_for_others || self.input.read(cx).value() != self.initial_text
    }

    pub fn row_count(&self) -> usize {
        self.cells.len()
    }

    /// Whether this cell gets the text too.
    pub fn changes(&self, place: RowPlace, column: usize) -> bool {
        self.column == column && self.cells.iter().any(|(changed, _)| *changed == place)
    }
}

impl Editing {
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    pub fn has_changes(&self, cx: &App) -> bool {
        let is_typing = self.cell_editor.as_ref().is_some_and(|editor| editor.is_changed(cx));
        is_typing || self.is_saving() || !self.changes.is_empty()
    }

    pub fn read_only_reason(&self) -> Option<&str> {
        match &self.access {
            Some(Access::ReadOnly(reason)) => Some(reason),
            _ => None,
        }
    }

    pub fn can_add_rows(&self) -> bool {
        matches!(&self.access, Some(Access::Editable(rules)) if rules.can_add_rows)
    }

    fn rules(&self, column: usize) -> Option<&ColumnRules> {
        match &self.access {
            Some(Access::Editable(rules)) => rules.columns.get(column),
            _ => None,
        }
    }

    /// Whether a new row may fill in this column.
    pub fn is_column_open(&self, column: usize) -> bool {
        self.rules(column).is_some_and(|rules| rules.locked.is_none())
    }

    pub fn accepts_null(&self, column: usize) -> bool {
        self.rules(column).is_some_and(|rules| rules.accepts_null)
    }

    /// What the server makes of a column that a new row leaves out. None for NULL.
    pub fn missing_text(&self, column: usize) -> Option<&'static str> {
        let rules = self.rules(column)?;
        match rules {
            _ if rules.has_default => Some(phrase!("default")),
            _ if rules.accepts_null => None,
            _ => Some(phrase!("required")),
        }
    }

    /// Forgets everything that refers to a row on screen, before the rows are replaced.
    pub fn forget_rows(&mut self) {
        self.changes = History::default();
        self.cell_editor = None;
        self.reading = None;
        self.error = None;
        self.notice = None;
    }
}

impl Grid {
    /// Why this row cannot be changed or deleted. None when it can.
    fn row_lock(&self, place: RowPlace) -> Option<String> {
        let source = self.source.as_ref()?;
        if let Some(reason) = self.editing.read_only_reason() {
            return Some(reason.to_owned());
        }
        if self.editing.is_saving() {
            return Some(tr!("Wait until the changes are saved."));
        }
        if self.is_reloading() {
            return Some(tr!("Wait until the rows are loaded."));
        }
        let RowPlace::Stored(row) = place else { return None };
        row_key(&source.table, &self.rows.row(row)).err().map(|error| format!("{error:#}."))
    }

    fn has_choices(&self, column: usize) -> bool {
        self.editing.rules(column).is_some_and(|rules| !rules.choices.is_empty())
    }

    fn cell_lock(&self, place: RowPlace, column: usize) -> Option<String> {
        if self.editing.changes.is_deleted(place) {
            return Some(tr!("This row will be deleted. Undo that to change it."));
        }
        let is_column_locked = || self.editing.rules(column)?.locked.clone();
        self.row_lock(place).or_else(is_column_locked)
    }

    /// Why several rows cannot get the same value here.
    fn same_value_lock(&self, column: usize) -> Option<String> {
        let name = &self.columns[column].name;
        let key = &self.source.as_ref()?.table.key;
        let is_whole_key = key.len() == 1 && key.iter().all(|part| part.name == *name);
        is_whole_key.then(|| tr!("Each row needs its own %{name}.", name))
    }

    /// The value that is on screen or was typed. None when it is only on the server in full.
    pub fn known_value(&self, place: RowPlace, column: usize) -> Option<Option<String>> {
        match place {
            RowPlace::New(row) => Some(self.editing.changes.new_cell(row, column).cloned().flatten()),
            RowPlace::Stored(row) => match self.editing.changes.edited_cell(row, column) {
                Some(cell) => Some(cell.value.clone()),
                None => self.known_stored_value(row, column),
            },
        }
    }

    fn known_stored_value(&self, stored_row: usize, column: usize) -> Option<Option<String>> {
        if let Some(cell) = self.editing.changes.edited_cell(stored_row, column) {
            return Some(cell.original.clone());
        }
        let value = self.rows.get(stored_row, column);
        let is_preview = self.editing.rules(column).is_some_and(|rules| rules.is_preview);
        let is_whole = !is_preview && !value.is_some_and(is_cut);
        is_whole.then(|| value.map(str::to_owned))
    }

    /// All of it is one step to undo. Each cell comes with the value from before the edit.
    fn put(&mut self, cells: Vec<(NewValue, Option<String>)>) {
        self.editing.error = None;
        self.editing.notice = None;
        self.editing.changes.change(|changes| {
            for (NewValue { place, column, value }, original) in cells {
                match place {
                    RowPlace::New(row) => changes.fill_in(row, column, value),
                    RowPlace::Stored(row) => changes.edit(row, column, EditedCell { original, value }),
                }
            }
        });
    }
}

/// None stands for NULL.
struct NewValue {
    place: RowPlace,
    column: usize,
    value: Option<String>,
}

/// The cells that can change, and what to say about the others. An error when there is none.
fn without_locked<T>(
    cells: Vec<T>,
    lock: impl Fn(&T) -> Option<String>,
) -> Result<(Vec<T>, Option<String>), String> {
    let mut reasons = Vec::new();
    let mut open = Vec::new();
    for cell in cells {
        match lock(&cell) {
            Some(reason) => reasons.push(reason),
            None => open.push(cell),
        }
    }
    let Some(reason) = reasons.first() else { return Ok((open, None)) };
    if open.is_empty() {
        return Err(reason.clone());
    }
    let count = reasons.len();
    let text = counted!(
        count,
        "%{count} cell was left out. %{reason}",
        "%{count} cells were left out. %{reason}",
        count,
        reason
    );
    Ok((open, Some(text)))
}

pub fn explain(table: &mut Table, reason: impl Into<SharedString>, cx: &mut Context<Table>) {
    let editing = &mut table.delegate_mut().editing;
    editing.notice = Some(reason.into());
    // The button to undo belongs to the notice about saving.
    editing.undo_id = None;
    cx.notify();
}

/// Opens the cell for typing, or a larger editor when its value does not fit in one line.
pub fn start(table: &mut Table, row: usize, column: usize, window: &mut Window, cx: &mut Context<Table>) {
    open(table, row, column, None, window, cx);
}

/// Someone just typed on the selected cell, as in a spreadsheet: the text takes the place of the value.
pub fn start_with(
    table: &mut Table,
    row: usize,
    column: usize,
    typed: String,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    open(table, row, column, Some(typed), window, cx);
}

fn open(
    table: &mut Table,
    row: usize,
    column: usize,
    typed: Option<String>,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    finish_cell(table, cx);
    let grid = table.delegate();
    if grid.source.is_none() || row >= grid.row_count() {
        return;
    }
    let place = grid.editing.changes.place_of(row);
    if let Some(reason) = grid.cell_lock(place, column) {
        return explain(table, reason, cx);
    }
    let rows = rows_with(table, row, Some(column), cx);
    let grid = table.delegate();
    if let Some(reason) = grid.same_value_lock(column).filter(|_| rows.len() > 1) {
        return explain(table, reason, cx);
    }
    let choices = grid.editing.rules(column).map(|rules| rules.choices.clone()).unwrap_or_default();
    if !choices.is_empty() {
        let typed = typed.unwrap_or_default().to_lowercase();
        let mut fitting = choices.iter().filter(|choice| choice.to_lowercase().starts_with(&typed));
        return match (fitting.next(), fitting.next()) {
            // One letter is enough where only one value begins with it.
            (Some(only), None) if !typed.is_empty() => {
                set_values(table, &rows, column, Some(only.clone()), window, cx);
            }
            _ => {
                // Several rows can hold different values, so none is marked.
                let current = if rows.len() == 1 { grid.known_value(place, column) } else { None };
                if rows.len() == 1 {
                    select_cell(table, row, column, cx);
                }
                scroll_to_cell(table, row, column, cx);
                open_choices(table, rows, current, column, MenuPlace::Under(place, column), window, cx);
            }
        };
    }
    let mut places: Vec<RowPlace> = rows.iter().map(|row| grid.editing.changes.place_of(*row)).collect();
    // The one that is typed in comes first.
    places.sort_by_key(|other| *other != place);
    let (places, left_out) = match without_locked(places, |place| grid.cell_lock(*place, column)) {
        Ok(open) => open,
        Err(reason) => return explain(table, reason, cx),
    };
    let is_block = table.delegate().cells.block.is_some();
    let selected_rows = if places.len() > 1 && !is_block { rows } else { Vec::new() };
    let cells = places.iter().map(|place| (*place, column)).collect();
    with_stored_values(table, cells, window, cx, move |table, originals, window, cx| {
        let grid = table.delegate();
        let original = originals.first().cloned().flatten();
        let value = grid.known_value(place, column).unwrap_or(original);
        let cells: Vec<_> = places.into_iter().zip(originals).collect();
        if needs_room(&grid.columns[column], grid.editing.rules(column), value.as_deref()) {
            open_value_editor(table, column, cells, value, window, cx);
        } else {
            let target = CellTarget { place, column, cells, left_out, selected_rows };
            open_cell_editor(table, target, value, window, cx);
            if let (Some(typed), Some(editor)) = (typed, &mut table.delegate_mut().editing.cell_editor) {
                editor.was_typed_in = true;
                editor.input.clone().update(cx, |input, cx| input.replace(typed, window, cx));
            }
        }
    });
}

/// Where the text goes that is typed in a cell.
struct CellTarget {
    place: RowPlace,
    column: usize,
    cells: Vec<(RowPlace, Option<String>)>,
    left_out: Option<String>,
    selected_rows: Vec<usize>,
}

/// Shows the whole value with room to read it, and to change it where that is possible.
pub fn show_value(
    table: &mut Table,
    row: usize,
    column: usize,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    finish_cell(table, cx);
    let grid = table.delegate();
    if row >= grid.row_count() {
        return;
    }
    let place = grid.editing.changes.place_of(row);
    if matches!(grid.editing.access, Some(Access::Editable(_))) && grid.cell_lock(place, column).is_none() {
        let cell = vec![(place, column)];
        return with_stored_values(table, cell, window, cx, move |table, originals, window, cx| {
            let original = originals.into_iter().next().flatten();
            let value = table.delegate().known_value(place, column).unwrap_or_else(|| original.clone());
            open_value_editor(table, column, vec![(place, original)], value, window, cx);
        });
    }
    let name = SharedString::from(grid.columns[column].name.clone());
    let as_text = |value: Option<String>| value.unwrap_or_else(|| "NULL".into());
    let stored_row = match place {
        // The answer to a query holds all there is to show.
        RowPlace::Stored(row) if grid.source.is_some() && grid.known_value(place, column).is_none() => row,
        _ => {
            let text = grid.stand_in(row, column).unwrap_or_else(|| grid.text(row, column));
            return value_editor::show(name, text, value_editor::Shown::Whole, window, cx);
        }
    };
    let start = grid.text(row, column);
    let Some(values) = read_whole_values(grid, vec![(stored_row, vec![column])], cx) else {
        return value_editor::show(name, start, value_editor::Shown::Start, window, cx);
    };
    let reading = cx.spawn_in(window, async move |_, cx| {
        let values = values.await;
        _ = cx.update(|window, cx| match values {
            Ok(values) => {
                let text = as_text(only_value(values));
                value_editor::show(name, text, value_editor::Shown::Whole, window, cx);
            }
            Err(_) => value_editor::show(name, start, value_editor::Shown::Start, window, cx),
        });
    });
    table.delegate_mut().editing.reading = Some(reading);
}

/// A line of input would lose line breaks and tabs.
fn needs_room(column: &Column, rules: Option<&ColumnRules>, value: Option<&str>) -> bool {
    let is_json = matches!(column.data_type.as_str(), "json" | "jsonb");
    let is_preview = rules.is_some_and(|rules| rules.is_preview);
    is_json || is_preview || value.is_some_and(|value| is_cut(value) || value.contains(char::is_control))
}

/// Goes on with the values that the server had when the rows were read, which are whole and never cut.
fn with_stored_values(
    table: &mut Table,
    cells: Vec<(RowPlace, usize)>,
    window: &mut Window,
    cx: &mut Context<Table>,
    go_on: impl FnOnce(&mut Table, Vec<Option<String>>, &mut Window, &mut Context<Table>) + 'static,
) {
    let grid = table.delegate_mut();
    let known = cells.iter().map(|(place, column)| match place {
        RowPlace::New(_) => Some(None),
        RowPlace::Stored(row) => grid.known_stored_value(*row, *column),
    });
    let known: Vec<Option<Option<String>>> = known.collect();
    let unknown = cells.iter().zip(&known).filter_map(|((place, column), value)| match place {
        RowPlace::Stored(row) if value.is_none() => Some((*row, vec![*column])),
        _ => None,
    });
    let unknown: Vec<(usize, Vec<usize>)> = unknown.collect();
    if unknown.is_empty() {
        grid.editing.reading = None;
        return go_on(table, known.into_iter().map(Option::flatten).collect(), window, cx);
    }
    let Some(values) = read_whole_values(grid, unknown, cx) else { return };
    grid.editing.notice = Some(tr!("Reading the whole value").into());
    grid.editing.undo_id = None;
    let reading = cx.spawn_in(window, async move |table, cx| {
        let values = values.await;
        _ = table.update_in(cx, |table, window, cx| {
            table.delegate_mut().editing.notice = None;
            match values {
                Ok(read) => {
                    let mut read = read.into_iter().map(|row| row.into_iter().next().flatten());
                    let whole = known.into_iter().map(|value| value.unwrap_or_else(|| read.next().flatten()));
                    go_on(table, whole.collect(), window, cx);
                }
                Err(error) => explain(table, format!("{error:#}"), cx),
            }
            cx.notify();
        });
    });
    table.delegate_mut().editing.reading = Some(reading);
    cx.notify();
}

/// The whole values of these columns, for each stored row. None when a row cannot be named.
pub fn read_whole_values(
    grid: &Grid,
    wanted: Vec<(usize, Vec<usize>)>,
    cx: &App,
) -> Option<impl Future<Output = anyhow::Result<Vec<Row>>> + use<>> {
    let Source { server, table } = grid.source.clone()?;
    let keys = wanted.iter().map(|(row, _)| row_key(&table, &grid.rows.row(*row)).ok());
    let keys = keys.collect::<Option<Vec<_>>>()?;
    Some(runtime::spawn(cx, async move {
        let mut rows = Vec::new();
        for (key, (_, columns)) in keys.iter().zip(wanted) {
            let mut values = Row::new();
            for column in columns {
                values.push(server.whole_value(&table, key, column).await?);
            }
            rows.push(values);
        }
        Ok(rows)
    }))
}

fn only_value(rows: Vec<Row>) -> Option<String> {
    rows.into_iter().flatten().next().flatten()
}

fn open_cell_editor(
    table: &mut Table,
    target: CellTarget,
    value: Option<String>,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let CellTarget { place, column, cells, left_out, selected_rows } = target;
    let initial_text = SharedString::from(value.unwrap_or_default());
    let input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).default_value(initial_text.clone());
        input.select_all(window, cx);
        input
    });
    let blurred = cx.subscribe_in(&input, window, |table, input, event, window, cx| {
        let Some(editor) = &mut table.delegate_mut().editing.cell_editor else { return };
        let dates = editor.dates.as_ref().map(|open| open.chooser.clone());
        match event {
            InputEvent::Change => {
                editor.was_typed_in = true;
                if let Some(chooser) = dates {
                    let text = input.read(cx).value();
                    chooser.update(cx, |chooser, cx| chooser.show(&text, window, cx));
                }
            }
            InputEvent::Blur if !dates.is_some_and(|dates| dates.read(cx).is_focused(window, cx)) => {
                finish_cell(table, cx);
            }
            _ => {}
        }
    });
    let chooser = new_date_chooser(table.delegate(), column, Some(&initial_text), window, cx);
    let dates = chooser
        .map(|chooser| OpenDates { _events: cx.subscribe_in(&chooser, window, on_date_event), chooser });
    input.focus_handle(cx).focus(window, cx);
    let row = table.delegate().editing.changes.row_on_screen(place);
    // The highlight of a selected cell would cover what is typed.
    table.clear_selection(cx);
    scroll_to_cell(table, row, column, cx);
    let editor = CellEditor {
        place,
        column,
        input,
        dates,
        cells,
        left_out,
        selected_rows,
        initial_text,
        was_typed_in: false,
        _blurred: blurred,
    };
    table.delegate_mut().editing.cell_editor = Some(editor);
    cx.notify();
}

/// Every value the column can have, and NULL as the last one where it is accepted. Gives the picked one to all `rows`.
fn open_choices(
    table: &mut Table,
    rows: Vec<usize>,
    current: Option<Option<String>>,
    column: usize,
    place: MenuPlace,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let Some(rules) = table.delegate().editing.rules(column) else { return };
    let null = rules.accepts_null.then_some(None);
    let values = rules.choices.clone().into_iter().map(Some).chain(null);
    let entity = cx.entity();
    let menu = PopupMenu::build(window, cx, |menu, _, _| {
        let menu = menu.scrollable(true).max_h(px(300.));
        let menu = if rows.len() > 1 { menu.label(tr!("%{count} rows", count = rows.len())) } else { menu };
        values.fold(menu, |menu, value| {
            let is_current = current.as_ref() == Some(&value);
            let (rows, table) = (rows.clone(), entity.clone());
            let item = match &value {
                Some(value) => PopupMenuItem::new(value.clone()),
                None => PopupMenuItem::element(|_, cx| {
                    Label::new("NULL").text_color(cx.theme().muted_foreground.opacity(0.6))
                })
                .accessibility_label("NULL"),
            };
            menu.item(item.checked(is_current).on_click(move |_, window, cx| {
                table.update(cx, |table, cx| {
                    set_values(table, &rows, column, value.clone(), window, cx);
                });
            }))
        })
    });
    open_menu(table, menu, place, window, cx);
}

/// Offers the values or the dates of a column. False for a column that has neither.
fn open_chooser(
    table: &mut Table,
    rows: &[usize],
    current: Option<Option<String>>,
    column: usize,
    place: MenuPlace,
    window: &mut Window,
    cx: &mut Context<Table>,
) -> bool {
    if table.delegate().has_choices(column) {
        open_choices(table, rows.to_vec(), current, column, place, window, cx);
        return true;
    }
    let value = current.flatten();
    let Some(chooser) = new_date_chooser(table.delegate(), column, value.as_deref(), window, cx) else {
        return false;
    };
    let rows = rows.to_vec();
    open_date_chooser(table, chooser, place, window, cx, move |table, value, window, cx| {
        set_values(table, &rows, column, value, window, cx);
    });
    true
}

/// A click on a value of the form beside the rows, which opens the choices where it was clicked.
pub fn open_from_form(
    table: &mut Table,
    row: usize,
    column: usize,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    finish_cell(table, cx);
    let grid = table.delegate();
    let place = grid.editing.changes.place_of(row);
    let can_change = matches!(grid.editing.access, Some(Access::Editable(_)));
    if can_change && grid.cell_lock(place, column).is_none() {
        let current = grid.known_value(place, column);
        let at = MenuPlace::At(window.mouse_position());
        if open_chooser(table, &[row], current, column, at, window, cx) {
            return;
        }
    }
    show_value(table, row, column, window, cx);
}

/// None for a column that holds no date.
fn new_date_chooser(
    grid: &Grid,
    column: usize,
    value: Option<&str>,
    window: &mut Window,
    cx: &mut Context<Table>,
) -> Option<Entity<DateChooser>> {
    let engine = grid.source.as_ref()?.server.engine();
    let shape = DateShape::of(engine, &grid.columns[column].data_type)?;
    let accepts_null = grid.editing.accepts_null(column);
    Some(cx.new(|cx| DateChooser::new(shape, value, accepts_null, window, cx)))
}

/// The input and the calendar under it show the same value, whichever the person uses.
fn on_date_event(
    table: &mut Table,
    chooser: &Entity<DateChooser>,
    event: &DateEvent,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let Some(editor) = &table.delegate().editing.cell_editor else { return };
    let (input, column) = (editor.input.clone(), editor.column);
    match event {
        DateEvent::Changed => {
            let Some(value) = chooser.read(cx).value(cx) else { return };
            if let Some(editor) = &mut table.delegate_mut().editing.cell_editor {
                editor.was_typed_in = true;
            }
            if input.read(cx).value() != value {
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
            if !chooser.read(cx).has_time() {
                input.focus_handle(cx).focus(window, cx);
            }
        }
        DateEvent::Null => {
            let changes = &table.delegate().editing.changes;
            let rows: Vec<usize> =
                editor.cells.iter().map(|(place, _)| changes.row_on_screen(*place)).collect();
            cancel_cell(table, window, cx);
            set_values(table, &rows, column, None, window, cx);
        }
        DateEvent::Cancelled => cancel_cell(table, window, cx),
        DateEvent::Done => finish_cell(table, cx),
        DateEvent::Left if !input.focus_handle(cx).is_focused(window) => finish_cell(table, cx),
        DateEvent::Left => {}
    }
}

fn open_value_editor(
    table: &mut Table,
    column: usize,
    cells: Vec<(RowPlace, Option<String>)>,
    value: Option<String>,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let grid = table.delegate();
    let info = &grid.columns[column];
    let accepts_null = grid.editing.accepts_null(column);
    let is_for_many = cells.len() > 1;
    let name = if is_for_many {
        tr!("%{column} in %{count} rows", column = info.name, count = cells.len())
    } else {
        info.name.clone()
    };
    let content = value_editor::Content { name: name.into(), value: value.clone(), accepts_null };
    let view = cx.weak_entity();
    value_editor::open(content, window, cx, move |new_value, _, cx| {
        // Applying a NULL that nobody touched must not make it empty text.
        let is_untouched_null = value.is_none() && new_value.as_deref() == Some("");
        // The other rows can hold something else.
        let is_same_text = !is_for_many && new_value.is_some() && new_value == value;
        if is_untouched_null || is_same_text {
            return;
        }
        let cells = cells.iter().map(|(place, original)| {
            (NewValue { place: *place, column, value: new_value.clone() }, original.clone())
        });
        let cells = cells.collect();
        _ = view.update(cx, |table, cx| {
            table.delegate_mut().put(cells);
            cx.notify();
        });
    });
}

/// Keeps what was typed, as a pending change.
pub fn finish_cell(table: &mut Table, cx: &mut Context<Table>) {
    let Some(editor) = table.delegate_mut().editing.cell_editor.take() else { return };
    let is_changed = editor.is_changed(cx);
    select_again(table, &editor, cx);
    if is_changed {
        let (column, value) = (editor.column, editor.input.read(cx).value().to_string());
        let cells = editor
            .cells
            .into_iter()
            .map(|(place, original)| (NewValue { place, column, value: Some(value.clone()) }, original));
        table.delegate_mut().put(cells.collect());
        if let Some(left_out) = editor.left_out {
            after_selecting(cx, |table, cx| explain(table, left_out, cx));
        }
    }
    cx.notify();
}

/// Selects what was selected before someone typed.
fn select_again(table: &mut Table, editor: &CellEditor, cx: &mut Context<Table>) {
    if let Some(block) = table.delegate().cells.block {
        table.set_selected_cell(block.anchor.row, block.anchor.column, cx);
    } else if editor.selected_rows.is_empty() {
        let row = table.delegate().editing.changes.row_on_screen(editor.place);
        select_cell(table, row, editor.column, cx);
    } else {
        table.set_selected_rows(editor.selected_rows.iter().copied(), cx);
    }
}

/// Selecting a cell takes away what was said about another one, and is only told about later.
fn after_selecting(cx: &mut Context<Table>, say: impl FnOnce(&mut Table, &mut Context<Table>) + 'static) {
    let table = cx.weak_entity();
    cx.defer(move |cx| _ = table.update(cx, say));
}

/// Forgets what was typed.
pub fn cancel_cell(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
    let Some(editor) = table.delegate_mut().editing.cell_editor.take() else { return };
    select_again(table, &editor, cx);
    table.focus_handle(cx).focus(window, cx);
    cx.notify();
}

#[derive(Clone, Copy)]
pub enum Direction {
    Forward,
    Backward,
}

/// Keeps what was typed and opens the next cell that can be changed, at the end of a row in the next one.
pub fn move_on(table: &mut Table, direction: Direction, window: &mut Window, cx: &mut Context<Table>) {
    let Some(editor) = &table.delegate().editing.cell_editor else { return };
    let grid = table.delegate();
    let columns = grid.shown_columns();
    let cells = grid.row_count() * columns.len();
    let cell_at = |cell: usize| (cell / columns.len(), columns[cell % columns.len()]);
    let Some(place) = columns.iter().position(|column| *column == editor.column) else { return };
    let current = grid.editing.changes.row_on_screen(editor.place) * columns.len() + place;
    let is_open = |cell: &(usize, usize)| {
        let (row, column) = *cell;
        grid.cell_lock(grid.editing.changes.place_of(row), column).is_none()
    };
    let next = match direction {
        Direction::Forward => (current + 1..cells).map(cell_at).find(is_open),
        Direction::Backward => (0..current).rev().map(cell_at).find(is_open),
    };
    table.focus_handle(cx).focus(window, cx);
    match next {
        Some((row, column)) => start(table, row, column, window, cx),
        None => finish_cell(table, cx),
    }
}

/// Gives the same value to a column of all these rows, in one step. None is NULL.
pub fn set_values(
    table: &mut Table,
    rows: &[usize],
    column: usize,
    value: Option<String>,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let cells = rows.iter().map(|row| (*row, column, value.clone())).collect();
    fill(table, cells, window, cx);
}

/// Each cell is a row, a column and its new value, where None stands for NULL. The ones that cannot change are left
/// out, and it says how many.
pub fn fill(
    table: &mut Table,
    cells: Vec<(usize, usize, Option<String>)>,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    finish_cell(table, cx);
    let grid = table.delegate();
    let cells = cells.into_iter().filter(|(row, ..)| *row < grid.row_count());
    let cells = cells.map(|(row, column, value)| {
        let place = grid.editing.changes.place_of(row);
        NewValue { place, column, value }
    });
    let cells: Vec<NewValue> = cells.collect();
    let key_values = cells.iter().filter(|cell| grid.same_value_lock(cell.column).is_some());
    let key_values: Vec<_> = key_values.map(|cell| &cell.value).collect();
    let repeats_key = key_values.iter().collect::<HashSet<_>>().len() < key_values.len();
    let lock = |cell: &NewValue| {
        let accepts_null = grid.editing.accepts_null(cell.column);
        let refuses_null = cell.value.is_none() && !accepts_null;
        let name = &grid.columns[cell.column].name;
        let lock = grid.cell_lock(cell.place, cell.column);
        let lock = lock.or_else(|| grid.same_value_lock(cell.column).filter(|_| repeats_key));
        lock.or_else(|| refuses_null.then(|| tr!("%{name} does not accept NULL.", name)))
    };
    let (cells, left_out) = match without_locked(cells, lock) {
        Ok(open) => open,
        Err(reason) => return explain(table, reason, cx),
    };
    let places = cells.iter().map(|cell| (cell.place, cell.column)).collect();
    with_stored_values(table, places, window, cx, move |table, originals, _, cx| {
        table.delegate_mut().put(cells.into_iter().zip(originals).collect());
        if let Some(left_out) = left_out {
            after_selecting(cx, |table, cx| explain(table, left_out, cx));
        }
        cx.notify();
    });
}

pub fn add_row(table: &mut Table, window: &mut Window, cx: &mut Context<Table>) {
    let editing = &table.delegate().editing;
    if matches!(editing.access, Some(Access::Editable(_))) && !editing.can_add_rows() {
        return explain(table, tr!("Rows cannot be added here."), cx);
    }
    show_new_row(table, Default::default(), window, cx);
}

fn show_new_row(table: &mut Table, values: NewRow, window: &mut Window, cx: &mut Context<Table>) {
    show_new_rows(table, vec![values], window, cx);
}

/// Adds them in one step, and selects the first one.
pub fn show_new_rows(table: &mut Table, rows: Vec<NewRow>, window: &mut Window, cx: &mut Context<Table>) {
    finish_cell(table, cx);
    if let Some(reason) = table.delegate().row_lock(RowPlace::New(0)) {
        return explain(table, reason, cx);
    }
    let editing = &mut table.delegate_mut().editing;
    editing.notice = None;
    editing.error = None;
    let first = editing.changes.added_count();
    editing.changes.change(|changes| rows.into_iter().for_each(|row| _ = changes.add(row)));
    let row = editing.changes.row_on_screen(RowPlace::New(first));
    let grid = table.delegate();
    // Starts at the first value that the server does not fill in.
    let first_column = grid.shown_columns().iter().copied().find(|column| {
        grid.editing.rules(*column).is_some_and(|rules| rules.locked.is_none() && !rules.has_default)
    });
    let column = first_column.or(grid.shown_columns().first().copied()).unwrap_or(0);
    table.clear_selection(cx);
    select_cell(table, row, column, cx);
    scroll_to_cell(table, row, column, cx);
    table.focus_handle(cx).focus(window, cx);
    table.refresh(cx);
    cx.notify();
}

/// Copies a row with whole values. The server gives the copy a key of its own when it can.
pub fn duplicate_row(table: &mut Table, row: usize, window: &mut Window, cx: &mut Context<Table>) {
    finish_cell(table, cx);
    let grid = table.delegate();
    let Some(source) = grid.source.clone() else { return };
    let place = grid.editing.changes.place_of(row);
    if let Some(reason) = grid.row_lock(place) {
        return explain(table, reason, cx);
    }
    let stored_row = match place {
        RowPlace::New(row) => {
            let values = grid.editing.changes.new_row(row);
            return show_new_row(table, values, window, cx);
        }
        RowPlace::Stored(row) => row,
    };
    let is_copied = |column: &usize| {
        let is_key = source.table.key.iter().any(|key| key.name == grid.columns[*column].name);
        let rules = grid.editing.rules(*column);
        rules.is_some_and(|rules| rules.locked.is_none() && !(is_key && rules.has_default))
    };
    let mut values = NewRow::new();
    let mut unknown_columns = Vec::new();
    for column in (0..grid.column_count()).filter(is_copied) {
        match grid.known_value(place, column) {
            Some(value) => _ = values.insert(column, value),
            None => unknown_columns.push(column),
        }
    }
    if unknown_columns.is_empty() {
        return show_new_row(table, values, window, cx);
    }
    let Some(whole_values) = read_whole_values(grid, vec![(stored_row, unknown_columns.clone())], cx) else {
        return;
    };
    let reading = cx.spawn_in(window, async move |table, cx| {
        let whole_values = whole_values.await;
        _ = table.update_in(cx, |table, window, cx| match whole_values {
            Ok(whole_values) => {
                values.extend(unknown_columns.into_iter().zip(whole_values.into_iter().flatten()));
                show_new_row(table, values, window, cx);
            }
            Err(error) => explain(table, format!("{error:#}"), cx),
        });
    });
    table.delegate_mut().editing.reading = Some(reading);
    explain(table, tr!("Reading the whole row"), cx);
}

/// The selected rows, or the row of the selected cell.
pub fn selected_rows(table: &Table, cx: &App) -> Vec<usize> {
    if let Some(block) = table.delegate().cells.block {
        return block.rows().collect();
    }
    let rows = table.selected_rows(cx);
    if !rows.is_empty() {
        return rows;
    }
    selected_cell(table).map(|(row, _)| row).into_iter().collect()
}

/// Adds the row to the selected ones, or takes it away.
pub fn toggle_row(table: &mut Table, row: usize, cx: &mut Context<Table>) {
    let mut rows = selected_rows(table, cx);
    match rows.iter().position(|selected| *selected == row) {
        Some(place) => _ = rows.remove(place),
        None => rows.push(row),
    }
    table.set_selected_rows(rows, cx);
}

/// Every row between the first one that was selected and this one.
pub fn select_rows_to(table: &mut Table, row: usize, cx: &mut Context<Table>) {
    let first = selected_rows(table, cx).first().copied().unwrap_or(row);
    table.set_selected_rows(first.min(row)..=first.max(row), cx);
}

pub fn delete_rows(table: &mut Table, rows: &[usize], cx: &mut Context<Table>) {
    finish_cell(table, cx);
    let grid = table.delegate();
    let places: Vec<RowPlace> = rows.iter().map(|row| grid.editing.changes.place_of(*row)).collect();
    if let Some(reason) = places.iter().find_map(|place| grid.row_lock(*place)) {
        return explain(table, reason, cx);
    }
    let editing = &mut table.delegate_mut().editing;
    editing.notice = None;
    editing.error = None;
    editing.changes.change(|changes| changes.delete(&places));
    // Rows below a new one that went away have moved up.
    table.clear_selection(cx);
    table.refresh(cx);
    cx.notify();
}

pub fn undo_rows(table: &mut Table, rows: &[usize], cx: &mut Context<Table>) {
    table.delegate_mut().editing.cell_editor = None;
    if table.delegate().editing.is_saving() {
        return;
    }
    let changes = &mut table.delegate_mut().editing.changes;
    let places: Vec<RowPlace> = rows.iter().map(|row| changes.place_of(*row)).collect();
    changes.change(|changes| changes.undo(&places));
    table.clear_selection(cx);
    table.refresh(cx);
    cx.notify();
}

/// Takes the last step back, or repeats the one that was taken back last. Does nothing without one.
pub fn step(table: &mut Table, step: fn(&mut History) -> bool, cx: &mut Context<Table>) {
    let editing = &mut table.delegate_mut().editing;
    if editing.is_saving() || !step(&mut editing.changes) {
        return;
    }
    // They belong to rows that may be gone.
    editing.cell_editor = None;
    editing.reading = None;
    editing.notice = None;
    editing.error = None;
    table.delegate_mut().cells.block = None;
    let row_count = table.delegate().row_count();
    if selected_cell(table).is_some_and(|(row, _)| row >= row_count) || !table.selected_rows(cx).is_empty() {
        table.clear_selection(cx);
    }
    table.refresh(cx);
    cx.notify();
}

pub fn discard(table: &mut Table, cx: &mut Context<Table>) {
    if table.delegate().editing.is_saving() {
        return;
    }
    table.delegate_mut().editing.forget_rows();
    table.clear_selection(cx);
    table.refresh(cx);
    cx.notify();
}

/// The pending changes in the order they are given to the server.
pub fn pending(grid: &Grid) -> anyhow::Result<Vec<(RowPlace, Change)>> {
    match &grid.source {
        Some(source) => grid.editing.changes.to_save(&source.table, &grid.rows),
        None => Ok(Vec::new()),
    }
}

/// Shows the exact statements, and saves them once the person confirms.
pub fn review_and_save(table: &Entity<Table>, window: &mut Window, cx: &mut App) {
    let prepared = table.update(cx, |table, cx| {
        finish_cell(table, cx);
        let grid = table.delegate_mut();
        let source = grid.source.clone()?;
        if grid.editing.is_saving() || grid.is_reloading() || grid.editing.changes.is_empty() {
            return None;
        }
        grid.editing.error = None;
        grid.editing.notice = None;
        cx.notify();
        let prepared = pending(grid).and_then(|pending| {
            let (places, changes): (Vec<_>, Vec<_>) = pending.into_iter().unzip();
            let statements = source.server.statements(&source.table, &changes)?;
            Ok((places, changes, statements))
        });
        match prepared {
            Ok((places, changes, statements)) => Some((source, places, changes, statements)),
            Err(error) => {
                grid.editing.error = Some(format!("{error:#}").into());
                None
            }
        }
    });
    let Some((source, places, changes, statements)) = prepared else { return };
    let known_loss = table.update(cx, |table, _| table.delegate_mut().editing.known_loss.take());
    let looked = runtime::spawn(cx, {
        let (source, changes) = (source.clone(), changes.clone());
        async move {
            Ok(match known_loss {
                Some(loss) => Outlook::CannotBeUndone(loss),
                None => source.server.outlook_of_changes(&source.table, &changes).await,
            })
        }
    });
    let shown_table = table.clone();
    let task = window.spawn(cx, async move |cx| {
        let outlook = looked.await.unwrap_or_else(undo::why_not);
        _ = cx.update(|window, cx| {
            shown_table.update(cx, |table, cx| {
                let editing = &mut table.delegate_mut().editing;
                editing.saving = None;
                editing.notice = None;
                cx.notify();
            });
            let change = guard::Change {
                statements,
                rows: Some(changes.len() as u64),
                table: Some(source.table.relation.name.clone()),
                undo: source.server.undo_of_save(),
                author: Author::Person,
                outlook,
                more: None,
            };
            let server = source.server.clone();
            let table = shown_table.clone();
            approval::ask_unless_development(change, &server, window, cx, move |approval, _, cx| {
                table.update(cx, |table, cx| save(table, source, places, changes, approval, cx));
            });
        });
    });
    // Nothing can be typed until the dialog is there, so it shows what will be saved.
    table.update(cx, |table, cx| {
        let editing = &mut table.delegate_mut().editing;
        editing.saving = Some(task);
        editing.notice = Some(tr!("Checking whether this can be undone").into());
        cx.notify();
    });
}

fn save(
    table: &mut Table,
    source: Source,
    places: Vec<RowPlace>,
    changes: Vec<Change>,
    approval: Approval,
    cx: &mut Context<Table>,
) {
    let undo_id = approval.undo_id();
    let saved =
        runtime::spawn(cx, async move { source.server.save(&source.table, &changes, approval).await });
    table.delegate_mut().editing.saving = Some(cx.spawn(async move |table, cx| {
        let saved = saved.await;
        _ = table.update(cx, |table, cx| finish_saving(table, places, saved, undo_id, cx));
    }));
    cx.notify();
}

fn finish_saving(
    table: &mut Table,
    places: Vec<RowPlace>,
    saved: anyhow::Result<Vec<Option<Row>>>,
    undo_id: Option<String>,
    cx: &mut Context<Table>,
) {
    let selected = current_cell(table, cx);
    let grid = table.delegate_mut();
    grid.editing.saving = None;
    match saved {
        Ok(rows) => {
            let saved: Vec<_> = places.into_iter().zip(rows).collect();
            let gone = saved.iter().filter(|(_, row)| row.is_none());
            let gone: Vec<usize> =
                gone.map(|(place, _)| grid.editing.changes.row_on_screen(*place)).collect();
            let touched_stored_rows =
                saved.iter().filter(|(place, _)| matches!(place, RowPlace::Stored(_))).count();
            grid.rows = rows_after_saving(&grid.rows, grid.column_count(), &saved);
            grid.read_again_before_next_page(touched_stored_rows);
            grid.editing.forget_rows();
            grid.editing.has_saved = true;
            grid.note_replaced_rows();
            table.clear_selection(cx);
            table.refresh(cx);
            // The next edit starts where this one was.
            if let Some((row, column)) = selected.filter(|(row, _)| !gone.contains(row)) {
                let gone_above = gone.iter().filter(|gone| **gone < row).count();
                select_cell(table, row - gone_above, column, cx);
            }
            after_selecting(cx, move |table, cx| {
                explain(table, tr!("Saved %{changes}", changes = format_changes(saved.len())), cx);
                table.delegate_mut().editing.undo_id = undo_id;
            });
        }
        Err(error) => {
            grid.editing.error = Some(format!("{error:#}").into());
            // The next review then says so.
            grid.editing.known_loss = undo::loss_of(&error);
        }
    }
    cx.notify();
}

/// Goes on at once when nothing would be lost, and otherwise after the person agreed to lose it.
pub fn leave(
    table: &Entity<Table>,
    window: &mut Window,
    cx: &mut App,
    go_on: impl Fn(&mut Window, &mut App) + 'static,
) {
    table.update(cx, |table, cx| finish_cell(table, cx));
    if !table.read(cx).delegate().editing.has_changes(cx) {
        return go_on(window, cx);
    }
    ask_to_discard(table.clone(), window, cx, go_on);
}

/// Also for callers that hold the table, because it only touches it after a click.
pub fn ask_to_discard(
    table: Entity<Table>,
    window: &mut Window,
    cx: &mut App,
    go_on: impl Fn(&mut Window, &mut App) + 'static,
) {
    let go_on = std::rc::Rc::new(go_on);
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let editing = &table.read(cx).delegate().editing;
        if editing.is_saving() {
            return dialog
                .title(tr!("Changes are being saved"))
                .description(tr!("Wait a moment and try again."))
                .button_props(DialogButtonProps::default().ok_text(tr!("Close")));
        }
        let count = editing.changes.count();
        let (table, go_on) = (table.clone(), go_on.clone());
        let buttons = DialogButtonProps::default()
            .ok_text(tr!("Discard"))
            .ok_variant(ButtonVariant::Danger)
            .cancel_text(tr!("Keep editing"))
            .show_cancel(true);
        dialog
            .title(tr!("Discard %{changes}?", changes = format_changes(count)))
            .description(if count == 1 {
                tr!("It is not saved yet.")
            } else {
                tr!("They are not saved yet.")
            })
            .button_props(buttons)
            .on_ok(move |_, window, cx| {
                table.update(cx, |table, cx| discard(table, cx));
                go_on(window, cx);
                true
            })
    });
}
