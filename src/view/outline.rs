//! What the tree of keys and the tree of documents share: how their lines look, and how the selected line and the
//! selected row of the grid follow each other.

use gpui_kit::{
    assets::IconName,
    base::{TreeEntry, TreeState},
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        list::ListItem,
        menu::PopupMenu,
        table::TableState,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    cell_block::current_cell,
    format::group_thousands,
    grid::{EditCell, Grid, ShowValue},
    grid_menu::row_items,
    sidebar::ROW_HEIGHT,
};
use crate::db::words::Words;

/// Its keys are the ones of the grid, without those that need a cell.
pub const KEY_CONTEXT: &str = "SwaleOutline";
/// The last line while the server has more.
pub const MORE: &str = "more";

const LEVEL: Pixels = px(16.);

type Table = TableState<Grid>;

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", EditCell, Some(KEY_CONTEXT)),
        KeyBinding::new("space", ShowValue, Some(KEY_CONTEXT)),
    ]);
}

/// Keeps the selection of the tree and of the grid on the same row, whichever moved last. The actions for rows, such
/// as deleting and copying, then work the same as in the table.
#[derive(Default)]
pub struct Follower {
    row_in_grid: Option<usize>,
}

impl Follower {
    /// The row that something else selected in the grid since the last look, such as a search.
    pub fn moved_row(&mut self, grid: &Entity<Table>, cx: &App) -> Option<usize> {
        let row = current_cell(grid.read(cx), cx).map(|(row, _)| row);
        let has_moved = row != self.row_in_grid;
        self.row_in_grid = row;
        row.filter(|_| has_moved)
    }

    pub fn select_row(&mut self, grid: &Entity<Table>, row: Option<usize>, cx: &mut App) {
        if row == self.row_in_grid {
            return;
        }
        self.row_in_grid = row;
        grid.update(cx, |table, cx| match row {
            Some(row) => table.set_selected_cell(row, 0, cx),
            None => table.clear_selection(cx),
        });
    }
}

/// A line of the tree with its arrow, when it can be opened, and what the caller puts after it. `spoken` says the
/// same as `content` to a screen reader.
pub fn line(index: usize, entry: &TreeEntry, spoken: String, content: Div, cx: &App) -> ListItem {
    let arrow = entry.is_folder().then(|| {
        let icon = if entry.is_expanded() { IconName::ChevronDown } else { IconName::ChevronRight };
        Icon::new(icon).with_size(px(12.)).text_color(cx.theme().muted_foreground)
    });
    let arrow = h_flex().flex_shrink_0().size_4().justify_center().children(arrow);
    ListItem::new(("outline-row", index))
        .accessibility_label(spoken)
        .h(ROW_HEIGHT)
        .py_0()
        .pr_3()
        .pl(px(8.) + LEVEL * entry.depth() as f32)
        .child(h_flex().w_full().min_w_0().gap_1p5().text_xs().child(arrow).child(content))
}

/// How a row looks that will be deleted or changed when the person saves.
pub fn mark_changes(content: Div, grid: &Grid, row: usize, cx: &App) -> Div {
    let place = grid.editing.changes.place_of(row);
    let is_deleted = grid.editing.changes.is_deleted(place);
    content.when(is_deleted, |this| this.line_through().text_color(cx.theme().muted_foreground))
}

/// Asks for the next page. The rows come in an order of the server's own, so nothing is loaded without a wish.
pub fn more_line(index: usize, grid: &Entity<Table>, cx: &App) -> ListItem {
    let (is_loading, words) = {
        let grid = grid.read(cx).delegate();
        (grid.is_loading(), grid.words())
    };
    let grid = grid.clone();
    let load = Button::new("load-more")
        .ghost()
        .xsmall()
        .label(tr!("Load more %{many}", many = tr!(words.many)))
        .loading(is_loading)
        .disabled(is_loading)
        .on_click(move |_, _, cx| load_more(&grid, cx));
    ListItem::new(("outline-row", index)).h(ROW_HEIGHT).py_0().pl(px(8.)).child(load)
}

pub fn load_more(grid: &Entity<Table>, cx: &mut App) {
    grid.update(cx, |table, cx| {
        let grid = table.delegate_mut();
        if grid.can_load_more() {
            grid.load_next_page(cx);
        }
    });
}

/// In the middle of an empty tree.
pub fn render_nothing(grid: &Entity<Table>, cx: &App) -> Div {
    let hint = grid.read(cx).delegate().empty_hint();
    h_flex().size_full().justify_center().text_sm().text_color(cx.theme().muted_foreground).children(hint)
}

/// What the menu of a row in the table offers for a whole row.
pub fn fill_row_menu(menu: PopupMenu, grid: &Entity<Table>, row: usize, cx: &App) -> PopupMenu {
    row_items(grid.read(cx).delegate(), menu, grid, row)
}

/// Such as "3 keys", or "3+ keys" while more of them may follow.
pub fn counted(count: usize, has_more: bool, words: Words) -> String {
    let more = if has_more { "+" } else { "" };
    format!("{}{more} {}", group_thousands(count as u64), words.for_count(count as u64))
}

/// Selects the same line again after the tree was built anew.
pub fn set_items(
    tree: &Entity<TreeState>,
    items: Vec<gpui_kit::base::TreeItem>,
    selected: Option<&SharedString>,
    cx: &mut App,
) {
    tree.update(cx, |tree, cx| {
        tree.set_items(items, cx);
        let index = selected.and_then(|id| tree.index_of(id));
        tree.set_selected_index(index, cx);
    });
}

pub fn selected_line(tree: &Entity<TreeState>, cx: &App) -> Option<SharedString> {
    tree.read(cx).selected_item().map(|item| item.id.clone())
}
