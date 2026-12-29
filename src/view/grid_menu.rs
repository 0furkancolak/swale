//! The keys and the menu around the rows.

use std::collections::BTreeSet;

use gpui_kit::{
    component::{
        menu::{ContextMenu, ContextMenuExt as _, PopupMenu, PopupMenuItem},
        table::{TableEvent, TableState},
    },
    *,
};

use super::{
    cell_block::{Block, Cell, cells_with, current_cell, rows_with},
    changes::RowPlace,
    copying::{self, CopyAs, can_copy_inserts},
    date_chooser::{DateChooser, DateEvent},
    editing,
    grid::{
        CopyValue, EditCell, ExtendDown, ExtendLeft, ExtendRight, ExtendUp, FirstColumn, FirstRow, Grid,
        KEY_CONTEXT, LastColumn, LastRow, PasteRows, SetNull, ShowValue, WriteStatement, change_layout,
        selected_cell,
    },
};
use crate::{clipboard::RowFormat, db::edit::Access};

/// What a key writes, without the ones that do something. Space shows the whole value.
fn typed_text(event: &KeyDownEvent) -> Option<String> {
    let Modifiers { platform, control, .. } = event.keystroke.modifiers;
    // AltGr counts as control and alt on Windows, and still writes.
    if (platform || control) && !event.prefer_character_input {
        return None;
    }
    let text = event.keystroke.key_char.clone()?;
    let is_text = !text.trim().is_empty() && !text.chars().any(char::is_control);
    is_text.then_some(text)
}

/// Around a grid, for its keys and its menu.
pub fn grid_scope(grid: &Entity<TableState<Grid>>, cx: &App) -> ContextMenu<Stateful<Div>> {
    let cell_menu =
        grid.read(cx).delegate().cell_menu.as_ref().and_then(|CellMenu { menu, place, .. }| {
            let MenuPlace::At(position) = *place else { return None };
            let menu = anchored().position(position).snap_to_window_with_margin(px(8.)).child(menu.clone());
            Some(deferred(menu).with_priority(1))
        });
    let (copied, pasted, emptied, menu_of) = (grid.clone(), grid.clone(), grid.clone(), grid.clone());
    let (edited, shown, typed) = (grid.clone(), grid.clone(), grid.clone());
    div()
        .id("grid")
        .key_context(KEY_CONTEXT)
        .on_action(move |_: &CopyValue, window, cx| {
            copied.update(cx, |table, cx| copying::copy_selection(table, window, cx));
        })
        .on_action(move |_: &PasteRows, window, cx| {
            pasted.update(cx, |table, cx| copying::paste(table, window, cx));
        })
        .on_action(move |_: &SetNull, window, cx| {
            emptied.update(cx, |table, cx| {
                if let Some((row, column)) = current_cell(table, cx) {
                    let cells = cells_with(table, row, column, cx).into_iter();
                    let emptied = cells.map(|(row, column)| (row, column, None)).collect();
                    editing::fill(table, emptied, window, cx);
                }
            });
        })
        .on_action(move |_: &EditCell, window, cx| {
            edited.update(cx, |table, cx| {
                if let Some((row, column)) = current_cell(table, cx) {
                    editing::start(table, row, column, window, cx);
                }
            });
        })
        .on_action(move |_: &ShowValue, window, cx| {
            shown.update(cx, |table, cx| {
                if let Some((row, column)) = current_cell(table, cx) {
                    editing::show_value(table, row, column, window, cx);
                }
            });
        })
        .on_key_down(move |event, window, cx| {
            let Some(text) = typed_text(event) else { return };
            typed.update(cx, |table, cx| {
                let is_typing = table.delegate().editing.cell_editor.is_some();
                if let (Some((row, column)), false) = (current_cell(table, cx), is_typing) {
                    // The input that opens now would take the same key once more.
                    cx.stop_propagation();
                    editing::start_with(table, row, column, text, window, cx);
                }
            });
        })
        .on_action(extending(grid, |_: &ExtendUp, end, _| Cell { row: end.row.saturating_sub(1), ..end }))
        .on_action(extending(grid, |_: &ExtendDown, end, last| Cell {
            row: last.row.min(end.row + 1),
            ..end
        }))
        .on_action(extending(grid, |_: &ExtendLeft, end, _| Cell {
            column: end.column.saturating_sub(1),
            ..end
        }))
        .on_action(extending(grid, |_: &ExtendRight, end, last| Cell {
            column: last.column.min(end.column + 1),
            ..end
        }))
        .on_action(moving(grid, |_: &FirstRow, cell, _| Cell { row: 0, ..cell }))
        .on_action(moving(grid, |_: &LastRow, cell, last| Cell { row: last.row, ..cell }))
        .on_action(moving(grid, |_: &FirstColumn, cell, _| Cell { column: 0, ..cell }))
        .on_action(moving(grid, |_: &LastColumn, cell, last| Cell { column: last.column, ..cell }))
        .context_menu(move |menu, _, cx| {
            let table = menu_of.read(cx);
            let clicked_row = table.right_clicked_row().map(|row| (row, None));
            let cell = selected_cell(table).map(|(row, column)| (row, Some(column)));
            match clicked_row.or(cell) {
                Some((row, column)) => fill_menu(menu, table, &menu_of, row, column, cx),
                None => menu,
            }
        })
        .children(cell_menu)
}

/// Makes the block of selected cells larger or smaller. `target` gets its end and the last cell that is loaded.
fn extending<A: Action>(
    grid: &Entity<TableState<Grid>>,
    target: fn(&A, Cell, Cell) -> Cell,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let grid = grid.clone();
    move |action, _, cx| {
        grid.update(cx, |table, cx| {
            let Some((row, column)) = table.selected_cell() else {
                // The table extends whole rows by itself.
                return cx.propagate();
            };
            let grid = table.delegate_mut();
            let last = Cell {
                row: grid.row_count().saturating_sub(1),
                column: grid.shown_columns().len().saturating_sub(1),
            };
            let anchor = Cell { row, column };
            let end = grid.cells.block.map_or(anchor, |block| block.end);
            let end = target(action, end, last);
            grid.cells.block = Some(Block { anchor, end });
            table.scroll_to_row(end.row, cx);
            table.scroll_to_col(end.column, cx);
            cx.notify();
        });
    }
}

/// `target` gets the selected cell and the last one that is loaded. Without a selected cell it starts at the first.
fn moving<A: Action>(
    grid: &Entity<TableState<Grid>>,
    target: fn(&A, Cell, Cell) -> Cell,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let grid = grid.clone();
    move |action, _, cx| {
        grid.update(cx, |table, cx| {
            let grid = table.delegate();
            let (rows, columns) = (grid.row_count(), grid.shown_columns().len());
            if rows == 0 || columns == 0 {
                return;
            }
            let (row, column) = table.selected_cell().unwrap_or((0, 0));
            let last = Cell { row: rows - 1, column: columns - 1 };
            let Cell { row, column } = target(action, Cell { row, column }, last);
            table.set_selected_cell(row, column, cx);
            table.scroll_to_row(row, cx);
            table.scroll_to_col(column, cx);
        });
    }
}

#[derive(Clone, Copy)]
pub enum MenuPlace {
    At(Point<Pixels>),
    Under(RowPlace, usize),
}

impl CellMenu {
    /// None when it opened elsewhere.
    pub fn render_under(&self, row: RowPlace, column: usize) -> Option<impl IntoElement + use<>> {
        let MenuPlace::Under(menu_row, menu_column) = self.place else { return None };
        (menu_row == row && menu_column == column).then(|| under_cell(self.menu.clone()))
    }
}

/// Floats over the rows, at the lower edge of the cell it is drawn in.
pub fn under_cell(content: impl IntoElement) -> impl IntoElement {
    let content = anchored().snap_to_window_with_margin(px(8.)).child(content);
    div().absolute().left_0().bottom_0().child(deferred(content).with_priority(1))
}

/// The menu of a cell or of the name of a column. The table keeps the right click on a cell to itself and only tells about it.
pub struct CellMenu {
    menu: AnyView,
    place: MenuPlace,
    _dismissed: Subscription,
}

pub fn open_on_right_click(
    table: &mut TableState<Grid>,
    _: &Entity<TableState<Grid>>,
    event: &TableEvent,
    window: &mut Window,
    cx: &mut Context<TableState<Grid>>,
) {
    let TableEvent::RightClickedCell(row, place) = *event else { return };
    let column = table.delegate().shown_columns().get(place).copied();
    let entity = cx.entity();
    let menu = PopupMenu::build(window, cx, |menu, _, cx| fill_menu(menu, table, &entity, row, column, cx));
    open_menu(table, menu, MenuPlace::At(window.mouse_position()), window, cx);
}

/// The menu of the name of a column.
pub fn open_column_menu(
    table: &mut TableState<Grid>,
    column: usize,
    window: &mut Window,
    cx: &mut Context<TableState<Grid>>,
) {
    let (grid, entity) = (table.delegate(), cx.entity());
    let name = grid.column_name(column).to_owned();
    let pin_label =
        if grid.layout().pinned.contains(&name) { tr!("Unpin column") } else { tr!("Pin to the left") };
    let pinned = name.clone();
    let pin = menu_item(pin_label, &entity, move |table, _, cx| {
        change_layout(table, |layout| toggle(&mut layout.pinned, &pinned), cx);
    });
    let hide = (grid.shown_columns().len() > 1).then(|| {
        menu_item(tr!("Hide column"), &entity, move |table, _, cx| {
            change_layout(table, |layout| toggle(&mut layout.hidden, &name), cx);
        })
    });
    let for_all = [(tr!("Change in all rows…"), Some(column)), (tr!("Delete all rows…"), None)]
        .into_iter()
        .filter_map(|(label, column)| {
            let statement = grid.statement_for_all(column)?;
            Some(menu_item(label, &entity, move |_, _, cx| cx.emit(WriteStatement(statement.clone()))))
        });
    let items: Vec<PopupMenuItem> = hide.into_iter().chain(for_all).collect();
    let menu =
        PopupMenu::build(window, cx, |menu, _, _| items.into_iter().fold(menu.item(pin), PopupMenu::item));
    open_menu(table, menu, MenuPlace::At(window.mouse_position()), window, cx);
}

/// Every column, with a mark at the ones that are shown.
pub fn fill_columns_menu(menu: PopupMenu, table: &Entity<TableState<Grid>>, cx: &App) -> PopupMenu {
    let grid = table.read(cx).delegate();
    let shown = grid.shown_columns();
    let items = grid.columns.iter().enumerate().map(|(index, column)| {
        let is_shown = shown.contains(&index);
        let is_last_one = is_shown && shown.len() == 1;
        let name = column.name.clone();
        menu_item(name.clone(), table, move |table, _, cx| {
            change_layout(table, |layout| toggle(&mut layout.hidden, &name), cx);
        })
        .checked(is_shown)
        .disabled(is_last_one)
    });
    items.fold(menu.scrollable(true).max_h(px(400.)), PopupMenu::item)
}

fn toggle(names: &mut BTreeSet<String>, name: &str) {
    if !names.remove(name) {
        names.insert(name.to_owned());
    }
}

pub fn open_menu(
    table: &mut TableState<Grid>,
    menu: Entity<PopupMenu>,
    place: MenuPlace,
    window: &mut Window,
    cx: &mut Context<TableState<Grid>>,
) {
    menu.focus_handle(cx).focus(window, cx);
    let dismissed = cx.subscribe_in(&menu, window, |table, menu, _: &DismissEvent, window, cx| {
        table.delegate_mut().cell_menu = None;
        // An item can have opened an input, which keeps the focus.
        if menu.focus_handle(cx).contains_focused(window, cx) {
            table.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    });
    table.delegate_mut().cell_menu = Some(CellMenu { menu: menu.into(), place, _dismissed: dismissed });
    cx.notify();
}

/// `choose` gets the picked date, or None for NULL. It is not called when nothing else was picked.
pub fn open_date_chooser(
    table: &mut TableState<Grid>,
    chooser: Entity<DateChooser>,
    place: MenuPlace,
    window: &mut Window,
    cx: &mut Context<TableState<Grid>>,
    choose: impl Fn(&mut TableState<Grid>, Option<String>, &mut Window, &mut Context<TableState<Grid>>) + 'static,
) {
    chooser.focus_handle(cx).focus(window, cx);
    let events = cx.subscribe_in(&chooser, window, move |table, chooser, event, window, cx| {
        let picked = match event {
            // The time may follow.
            DateEvent::Changed if chooser.read(cx).has_time() => return,
            DateEvent::Changed | DateEvent::Done | DateEvent::Left => {
                chooser.read(cx).new_value(cx).map(Some)
            }
            DateEvent::Null => Some(None),
            DateEvent::Cancelled => None,
        };
        if chooser.read(cx).is_focused(window, cx) {
            table.focus_handle(cx).focus(window, cx);
        }
        table.delegate_mut().cell_menu = None;
        if let Some(value) = picked {
            choose(table, value, window, cx);
        }
        cx.notify();
    });
    table.delegate_mut().cell_menu = Some(CellMenu { menu: chooser.into(), place, _dismissed: events });
    cx.notify();
}

fn fill_menu(
    menu: PopupMenu,
    table: &TableState<Grid>,
    entity: &Entity<TableState<Grid>>,
    row: usize,
    column: Option<usize>,
    cx: &App,
) -> PopupMenu {
    if row >= table.delegate().row_count() {
        return menu;
    }
    let rows = rows_with(table, row, column, cx);
    let cells = column.map(|column| cells_with(table, row, column, cx)).unwrap_or_default();
    row_menu(table.delegate(), menu, entity, row, column, rows, cells)
}

/// For a view that shows whole rows and no cells.
pub fn row_items(grid: &Grid, menu: PopupMenu, table: &Entity<TableState<Grid>>, row: usize) -> PopupMenu {
    row_menu(grid, menu, table, row, None, vec![row], Vec::new())
}

/// `rows` are the ones that the menu copies and deletes, `cells` the ones that it empties, `column` is None when the edge of the row was clicked.
fn row_menu(
    grid: &Grid,
    menu: PopupMenu,
    table: &Entity<TableState<Grid>>,
    row: usize,
    column: Option<usize>,
    rows: Vec<usize>,
    cells: Vec<(usize, usize)>,
) -> PopupMenu {
    let copy_items = copy_items(grid, table, column, &rows);
    let with_copy_items = |menu| copy_items.into_iter().fold(menu, PopupMenu::item);
    let menu = match column.and_then(|column| grid.reference_at(row, column)) {
        Some(reference) => menu
            .item(menu_item(tr!("Open row in %{table}", table = reference.table), table, move |_, _, cx| {
                cx.emit(reference.clone());
            }))
            .separator(),
        None => menu,
    };
    let menu = match column.and_then(|column| grid.filter_for(row, column)) {
        Some(filter) => menu
            .item(menu_item(
                tr!("Show only %{many} with this value", many = tr!(grid.words().many)),
                table,
                move |_, _, cx| cx.emit(filter.clone()),
            ))
            .separator(),
        None => menu,
    };
    if !matches!(grid.editing.access, Some(Access::Editable(_))) {
        return with_copy_items(menu);
    }
    let menu = match column {
        Some(column) => {
            let label = if rows.len() == 1 {
                tr!("Edit value")
            } else {
                tr!("Edit %{count} values", count = rows.len())
            };
            let edit = menu_item(label, table, move |table, window, cx| {
                editing::start(table, row, column, window, cx);
            });
            let fill_with = |label: String, value: Option<String>| {
                let cells = cells.clone();
                menu_item(label, table, move |table, window, cx| {
                    let cells = cells.iter().map(|(row, column)| (*row, *column, value.clone()));
                    editing::fill(table, cells.collect(), window, cx);
                })
            };
            menu.item(edit)
                .item(fill_with(tr!("Set to NULL"), None))
                .item(fill_with(tr!("Set to empty text"), Some(String::new())))
                .separator()
        }
        None => menu,
    };
    let words = grid.words();
    let places = || rows.iter().map(|row| grid.editing.changes.place_of(*row));
    let undo = places().any(|place| grid.editing.changes.is_changed(place)).then(|| {
        let rows = rows.clone();
        let label = tr!("Undo changes to %{rows}", rows = words.for_count(rows.len() as u64));
        menu_item(label, table, move |table, _, cx| editing::undo_rows(table, &rows, cx))
    });
    let duplicate = grid.editing.can_add_rows().then(|| {
        menu_item(tr!("Duplicate %{one}", one = tr!(words.one)), table, move |table, window, cx| {
            editing::duplicate_row(table, row, window, cx);
        })
    });
    let delete_label = match rows.len() {
        1 => tr!("Delete %{one}", one = tr!(words.one)),
        count => tr!("Delete %{count} %{many}", count, many = tr!(words.many)),
    };
    let delete = menu_item(delete_label, table, move |table, _, cx| editing::delete_rows(table, &rows, cx));
    let items = [undo, duplicate, Some(delete)].into_iter().flatten();
    with_copy_items(items.fold(menu, PopupMenu::item).separator())
}

fn copy_items(
    grid: &Grid,
    table: &Entity<TableState<Grid>>,
    column: Option<usize>,
    rows: &[usize],
) -> Vec<PopupMenuItem> {
    let item = |label: String, copy_as: CopyAs| {
        let rows = rows.to_vec();
        menu_item(label, table, move |table, window, cx| {
            copying::copy_rows(table, rows.clone(), copy_as, window, cx);
        })
    };
    let mut items = vec![
        item(tr!("Copy as CSV"), CopyAs::Rows(RowFormat::Csv)),
        item(tr!("Copy as JSON"), CopyAs::Rows(RowFormat::Json)),
        item(tr!("Copy as Markdown"), CopyAs::Rows(RowFormat::Markdown)),
    ];
    if can_copy_inserts(grid) {
        items.push(item(tr!("Copy as INSERT"), CopyAs::Inserts));
    }
    if let Some(column) = column {
        items.push(item(tr!("Copy as IN list"), CopyAs::InList { column }));
    }
    items
}

fn menu_item(
    label: impl Into<SharedString>,
    table: &Entity<TableState<Grid>>,
    act: impl Fn(&mut TableState<Grid>, &mut Window, &mut Context<TableState<Grid>>) + 'static,
) -> PopupMenuItem {
    let table = table.clone();
    PopupMenuItem::new(label)
        .on_click(move |_, window, cx| table.update(cx, |table, cx| act(table, window, cx)))
}
