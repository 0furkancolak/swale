//! Which cells are selected: a block of them, by dragging or with Shift and the arrows, or whole rows. One change
//! holds for all of them.

use std::ops::RangeInclusive;

use gpui_kit::{
    component::table::{TableEvent, TableState},
    *,
};

use super::{
    editing,
    grid::{Grid, selected_cell},
};

type Table = TableState<Grid>;

/// A place on screen. `column` counts the shown columns from the left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub row: usize,
    pub column: usize,
}

/// The table only knows one selected cell, which is the anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub anchor: Cell,
    pub end: Cell,
}

impl Block {
    pub fn rows(self) -> RangeInclusive<usize> {
        self.anchor.row.min(self.end.row)..=self.anchor.row.max(self.end.row)
    }

    pub fn columns(self) -> RangeInclusive<usize> {
        self.anchor.column.min(self.end.column)..=self.anchor.column.max(self.end.column)
    }

    pub fn contains(self, cell: Cell) -> bool {
        self.rows().contains(&cell.row) && self.columns().contains(&cell.column)
    }
}

/// The mouse button went down on a cell and is not up yet.
struct Press {
    cell: Cell,
    /// The cell was selected before, so letting go opens it.
    opens: bool,
}

#[derive(Default)]
pub struct CellSelection {
    pub block: Option<Block>,
    /// The row and the column that were clicked last while whole rows were selected. The keys go there.
    clicked: Option<(usize, usize)>,
    press: Option<Press>,
}

/// The table selected something else, so the block is over.
pub fn on_table_event(table: &mut Table, _: Entity<Table>, event: &TableEvent, _: &mut Context<Table>) {
    let grid = table.delegate_mut();
    // The selection is only hidden while someone types, and comes back afterwards.
    if grid.editing.cell_editor.is_some() {
        return;
    }
    let is_over = match *event {
        TableEvent::SelectCell(row, column) => {
            grid.cells.block.is_some_and(|block| block.anchor != Cell { row, column })
        }
        TableEvent::SelectRow(_) | TableEvent::SelectColumn(_) | TableEvent::ClearSelection => true,
        _ => false,
    };
    if is_over {
        grid.cells.block = None;
    }
}

pub fn remember_click(table: &mut Table, row: usize, column: usize) {
    table.delegate_mut().cells.clicked = Some((row, column));
}

/// The row and the column that the keys change, also while whole rows are selected.
pub fn current_cell(table: &Table, cx: &App) -> Option<(usize, usize)> {
    if let Some(cell) = selected_cell(table) {
        return Some(cell);
    }
    let (row, column) = table.delegate().cells.clicked?;
    let selected = table.selected_rows(cx);
    let row = if selected.contains(&row) { row } else { *selected.first()? };
    Some((row, column))
}

fn block_with(table: &Table, row: usize, column: usize) -> Option<Block> {
    let grid = table.delegate();
    let column = grid.shown_columns().iter().position(|shown| *shown == column)?;
    grid.cells.block.filter(|block| block.contains(Cell { row, column }))
}

/// The rows that change together with this one. `column` is None for the whole row.
pub fn rows_with(table: &Table, row: usize, column: Option<usize>, cx: &App) -> Vec<usize> {
    if let Some(block) = column.and_then(|column| block_with(table, row, column)) {
        return block.rows().collect();
    }
    if table.is_row_selected(row, cx) { table.selected_rows(cx) } else { vec![row] }
}

/// Row by row, all cells that change together with this one, as their row and their column.
pub fn cells_with(table: &Table, row: usize, column: usize, cx: &App) -> Vec<(usize, usize)> {
    match block_with(table, row, column) {
        Some(block) => cells_of(table.delegate(), block),
        None => rows_with(table, row, None, cx).into_iter().map(|row| (row, column)).collect(),
    }
}

pub fn columns_of(grid: &Grid, block: Block) -> Vec<usize> {
    grid.shown_columns().get(block.columns()).unwrap_or_default().to_vec()
}

pub fn cells_of(grid: &Grid, block: Block) -> Vec<(usize, usize)> {
    let columns = columns_of(grid, block);
    block.rows().flat_map(|row| columns.iter().map(move |column| (row, *column))).collect()
}

/// True when the cell is selected and opens when the button is let go. Otherwise the table selects it.
pub fn press(table: &mut Table, cell: Cell, cx: &mut Context<Table>) -> bool {
    let is_in_rows = table.selected_row_count(cx) > 1 && table.is_row_selected(cell.row, cx);
    let is_cell = table.selected_cell() == Some((cell.row, cell.column));
    let grid = table.delegate_mut();
    let is_in_block = grid.cells.block.is_some_and(|block| block.contains(cell));
    let opens = grid.source.is_some() && (is_in_rows || is_cell || is_in_block);
    if !opens {
        grid.cells.block = None;
    }
    grid.cells.press = Some(Press { cell, opens });
    cx.notify();
    opens
}

/// shortcut: the rows do not scroll while the mouse is dragged past the edge, Shift with the arrows does. Scroll here
/// when people select more than a screen with the mouse.
pub fn drag(
    table: &mut Table,
    cell: Cell,
    event: &MouseMoveEvent,
    window: &mut Window,
    cx: &mut Context<Table>,
) {
    let cells = &mut table.delegate_mut().cells;
    let Some(press) = &mut cells.press else { return };
    if event.pressed_button != Some(MouseButton::Left) {
        cells.press = None;
        return;
    }
    let block = Block { anchor: press.cell, end: cell };
    let has_moved = cells.block.is_some() || cell != press.cell;
    if !has_moved || cells.block == Some(block) {
        return;
    }
    press.opens = false;
    cells.block = Some(block);
    table.set_selected_cell(block.anchor.row, block.anchor.column, cx);
    table.focus_handle(cx).focus(window, cx);
    cx.notify();
}

pub fn release(table: &mut Table, cell: Cell, window: &mut Window, cx: &mut Context<Table>) {
    let Some(press) = table.delegate_mut().cells.press.take() else { return };
    let column = table.delegate().shown_columns().get(cell.column).copied();
    if let (true, Some(column)) = (press.opens && press.cell == cell, column) {
        editing::start(table, cell.row, column, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{Block, Cell};

    #[test]
    fn a_block_reaches_in_every_direction() {
        let block = Block { anchor: Cell { row: 5, column: 3 }, end: Cell { row: 2, column: 4 } };
        assert_eq!((block.rows(), block.columns()), (2..=5, 3..=4));
        assert!(block.contains(Cell { row: 3, column: 4 }));
        assert!(!block.contains(Cell { row: 3, column: 2 }));
    }
}
