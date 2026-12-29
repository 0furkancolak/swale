//! Documents and points as a tree: one line for each, and its fields with their types below it when it is open. A
//! document is read again when it opens, because the rows only hold the start of long values.

use std::{
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

use gpui_kit::{
    base::{TreeEvent, TreeItem, TreeState},
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        list::ListItem,
        menu::{PopupMenu, PopupMenuItem},
        spinner::Spinner,
        table::TableState,
        tree::tree,
    },
    *,
};

use super::{
    editing,
    format::push_cell,
    grid::{EditCell, Grid, ShowValue, Version},
    outline::{self, Follower, KEY_CONTEXT, MORE},
    similar::{SimilarClosed, SimilarPoints},
    value_editor,
};
use crate::{
    db::{
        document::Node,
        edit::{Access, row_key},
        similar::is_vector,
    },
    runtime, theme,
};

/// Of one list or object. The rest is in the value as a whole.
const MAX_CHILDREN: usize = 200;
/// Smaller objects start open, because there is room for them.
const MAX_FIELDS_OPEN: usize = 10;
/// Only Qdrant has a column of it, which holds everything that the other columns show one by one.
const PAYLOAD_TYPE: &str = "json";
const MAX_SUMMARY_CHARS: usize = 200;

type Table = TableState<Grid>;

enum Reading {
    Waiting { _task: Task<()> },
    Read(Node),
    Failed(String),
}

#[derive(Clone)]
enum Line {
    Document {
        row: usize,
    },
    Field(Field),
    /// Says why there is nothing, or how much is left out.
    Note {
        text: SharedString,
        is_problem: bool,
    },
    Waiting,
}

impl Line {
    fn spoken(&self, grid: &Grid) -> String {
        match self {
            Self::Document { row } => format!("{}, {}", name_of(grid, *row), summary_of(grid, *row)),
            Self::Field(field) => {
                let mut spoken = format!("{}: ", field.name);
                push_cell(&mut spoken, &field.shown_text(grid));
                spoken
            }
            Self::Note { text, .. } => text.to_string(),
            Self::Waiting => tr!("Reading"),
        }
    }
}

#[derive(Clone)]
struct Field {
    row: usize,
    /// The last part of its path.
    name: SharedString,
    /// The whole path, such as "address.city".
    path: SharedString,
    /// The column of the grid that this field is changed in. None for a field that can only be read here.
    column: Option<usize>,
    kind: &'static str,
    /// Of a list or an object how much it holds.
    text: SharedString,
    is_branch: bool,
}

impl Field {
    /// Its column when it holds this value alone. A field inside a payload is changed in the column of all of it.
    fn own_column(&self, grid: &Grid) -> Option<usize> {
        self.column.filter(|column| grid.columns[*column].name == self.path.as_ref())
    }

    fn edited_column(&self, grid: &Grid) -> Option<usize> {
        self.own_column(grid).filter(|column| grid.is_edited(self.row, *column))
    }

    /// What was typed counts from then on, although the server does not have it yet.
    fn shown_text(&self, grid: &Grid) -> String {
        match self.edited_column(grid) {
            Some(column) => grid.text(self.row, column),
            None => self.text.to_string(),
        }
    }
}

pub struct Documents {
    grid: Entity<Table>,
    tree: Entity<TreeState>,
    lines: Rc<HashMap<SharedString, Line>>,
    /// The open documents by the id of their line. A closed one is forgotten.
    read: HashMap<SharedString, Reading>,
    /// Which objects and lists the person opened or closed. The others are as they start.
    toggled: BTreeMap<SharedString, bool>,
    selected: Option<SharedString>,
    follower: Follower,
    version: Option<Version>,
    /// Instead of the documents, until it is closed.
    similar: Option<(Entity<SimilarPoints>, Subscription)>,
    _subscriptions: [Subscription; 3],
}

impl Focusable for Documents {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.tree.focus_handle(cx)
    }
}

impl Documents {
    pub fn new(grid: Entity<Table>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let subscriptions = [
            cx.observe_in(&grid, window, |view, _, _, cx| view.follow_grid(cx)),
            cx.observe_in(&tree, window, |view, _, _, cx| view.follow_tree(cx)),
            cx.subscribe(&tree, |view, _, event: &TreeEvent, cx| match event {
                TreeEvent::Expanded(line) => view.toggle(line.clone(), true, cx),
                TreeEvent::Collapsed(line) => view.toggle(line.clone(), false, cx),
            }),
        ];
        let mut view = Self {
            grid,
            tree,
            lines: Rc::default(),
            read: HashMap::new(),
            toggled: BTreeMap::new(),
            selected: None,
            follower: Follower::default(),
            version: None,
            similar: None,
            _subscriptions: subscriptions,
        };
        view.follow_grid(cx);
        // One open document shows at once what all of them look like.
        if view.grid.read(cx).delegate().row_count() > 0 {
            view.toggle(document_line(view.grid.read(cx).delegate(), 0), true, cx);
        }
        view
    }

    fn follow_grid(&mut self, cx: &mut Context<Self>) {
        let version = self.grid.read(cx).delegate().version();
        if self.version != Some(version) {
            let is_only_longer = self.version.is_some_and(|before| before.replaced == version.replaced);
            self.version = Some(version);
            if !is_only_longer {
                self.read_open_documents_again(cx);
            }
            self.build(cx);
        }
        if let Some(row) = self.follower.moved_row(&self.grid, cx) {
            let line = document_line(self.grid.read(cx).delegate(), row);
            self.tree.update(cx, |tree, cx| {
                tree.reveal_item(&line, ScrollStrategy::Center, cx);
                let index = tree.index_of(&line);
                tree.set_selected_index(index, cx);
            });
        }
        cx.notify();
    }

    fn follow_tree(&mut self, cx: &mut Context<Self>) {
        let selected = outline::selected_line(&self.tree, cx);
        if selected == self.selected {
            return;
        }
        self.selected = selected;
        let row = self.selected.as_ref().and_then(|line| match self.lines.get(line)? {
            Line::Document { row } | Line::Field(Field { row, .. }) => Some(*row),
            Line::Note { .. } | Line::Waiting => None,
        });
        self.follower.select_row(&self.grid, row, cx);
        cx.notify();
    }

    fn toggle(&mut self, line: SharedString, is_open: bool, cx: &mut Context<Self>) {
        let row = match self.lines.get(&line) {
            Some(Line::Document { row }) => *row,
            _ => {
                self.toggled.insert(line, is_open);
                return self.build(cx);
            }
        };
        if is_open {
            let reading = self.start_reading(line.clone(), row, cx);
            self.read.insert(line, reading);
        } else {
            self.read.remove(&line);
        }
        self.build(cx);
    }

    /// After saving or loading again. Documents that are no longer among the rows are closed.
    fn read_open_documents_again(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        let open_rows: Vec<(SharedString, usize)> = (0..grid.row_count())
            .map(|row| (document_line(grid, row), row))
            .filter(|(line, _)| self.read.contains_key(line))
            .collect();
        self.read.clear();
        for (line, row) in open_rows {
            let reading = self.start_reading(line.clone(), row, cx);
            self.read.insert(line, reading);
        }
    }

    fn start_reading(&self, line: SharedString, row: usize, cx: &mut Context<Self>) -> Reading {
        let grid = self.grid.read(cx).delegate();
        let Some(source) = grid.source.clone() else {
            return Reading::Failed(tr!("There is no connection"));
        };
        let key = match row_key(&source.table, &grid.rows.row(row)) {
            Ok(key) => key,
            Err(error) => return Reading::Failed(format!("{error:#}")),
        };
        let document = runtime::spawn(cx, async move { source.server.document(&source.table, &key).await });
        let task = cx.spawn(async move |view, cx| {
            let document = document.await;
            _ = view.update(cx, |view, cx| {
                let reading = match document {
                    Ok(document) => Reading::Read(document),
                    Err(error) => Reading::Failed(format!("{error:#}")),
                };
                view.read.insert(line, reading);
                view.build(cx);
            });
        });
        Reading::Waiting { _task: task }
    }

    fn build(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        let mut outline = Outline { grid, toggled: &self.toggled, lines: HashMap::new() };
        let mut items: Vec<TreeItem> = (0..grid.row_count())
            .map(|row| {
                let line = document_line(grid, row);
                let children = match self.read.get(&line) {
                    None => Vec::new(),
                    Some(reading) => outline.fields_of(&line, row, reading),
                };
                let is_open = self.read.contains_key(&line);
                outline.lines.insert(line.clone(), Line::Document { row });
                TreeItem::new(line, name_of(grid, row)).folder(true).children(children).expanded(is_open)
            })
            .collect();
        if grid.has_next_page() {
            items.push(TreeItem::new(MORE, tr!("Load more")));
        }
        self.lines = Rc::new(outline.lines);
        outline::set_items(&self.tree, items, self.selected.as_ref(), cx);
        cx.notify();
    }

    /// Enter and Space on the selected line.
    fn open_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = &self.selected else { return };
        if line == MORE {
            return outline::load_more(&self.grid, cx);
        }
        match self.lines.get(line) {
            Some(Line::Field(field)) if !field.is_branch || field.column.is_some() => {
                let field = field.clone();
                open_field(&self.grid, &field, window, cx);
            }
            Some(Line::Document { .. } | Line::Field(_)) => {
                window.dispatch_action(Box::new(base::actions::Confirm { secondary: false }), cx);
            }
            _ => {}
        }
    }

    fn show_similar(&mut self, row: usize, vector: usize, window: &mut Window, cx: &mut Context<Self>) {
        let grid = self.grid.clone();
        let similar = cx.new(|cx| SimilarPoints::new(&grid, row, vector, window, cx));
        let closed = cx.subscribe_in(&similar, window, |view, _, _: &SimilarClosed, window, cx| {
            view.similar = None;
            view.focus_handle(cx).focus(window, cx);
            cx.notify();
        });
        self.similar = Some((similar, closed));
        cx.notify();
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (lines, grid) = (self.lines.clone(), self.grid.clone());
        let (menu_lines, menu_grid) = (self.lines.clone(), self.grid.clone());
        let view = cx.weak_entity();
        let similar_view = view.clone();
        tree(&self.tree, move |index, entry, _, _, cx| {
            if entry.item().id == MORE {
                return outline::more_line(index, &grid, cx);
            }
            let Some(line) = lines.get(&entry.item().id) else {
                return ListItem::new(("outline-row", index));
            };
            let content = render_line(line, &grid, cx).children(render_similar_button(
                index,
                line,
                &grid,
                &similar_view,
                cx,
            ));
            let spoken = line.spoken(grid.read(cx).delegate());
            let item = outline::line(index, entry, spoken, content, cx);
            let Line::Field(field) = line else { return item };
            let (grid, field) = (grid.clone(), field.clone());
            item.on_click(move |event, window, cx| {
                if event.click_count() == 2 && !field.is_branch {
                    open_field(&grid, &field, window, cx);
                }
            })
        })
        .context_menu(move |_, entry, menu, _, cx| match menu_lines.get(&entry.item().id) {
            Some(Line::Document { row }) => fill_document_menu(menu, &menu_grid, *row, &view, cx),
            Some(Line::Field(field)) => fill_field_menu(menu, &menu_grid, field, cx),
            _ => menu,
        })
    }
}

impl Render for Documents {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((similar, _)) = &self.similar {
            return similar.clone().into_any_element();
        }
        if self.lines.is_empty() && !self.grid.read(cx).delegate().has_next_page() {
            return outline::render_nothing(&self.grid, cx).into_any_element();
        }
        div()
            .id("outline")
            .size_full()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|view, _: &EditCell, window, cx| view.open_line(window, cx)))
            .on_action(cx.listener(|view, _: &ShowValue, window, cx| view.open_line(window, cx)))
            .child(self.render_tree(cx))
            .into_any_element()
    }
}

/// Opens the editor where this field can be changed, and otherwise only shows the value.
fn open_field(grid: &Entity<Table>, field: &Field, window: &mut Window, cx: &mut App) {
    match field.column {
        Some(column) => grid.update(cx, |table, cx| {
            editing::open_from_form(table, field.row, column, window, cx);
        }),
        None => {
            let title = tr!("%{path}, read only", path = field.path);
            value_editor::show(title.into(), field.text.to_string(), value_editor::Shown::Whole, window, cx);
        }
    }
}

fn fill_document_menu(
    menu: PopupMenu,
    grid: &Entity<Table>,
    row: usize,
    view: &WeakEntity<Documents>,
    cx: &App,
) -> PopupMenu {
    let columns = grid.read(cx).delegate().columns.iter().enumerate();
    let vectors: Vec<(usize, String)> = columns
        .filter(|(_, column)| is_vector(column))
        .map(|(index, column)| (index, column.name.clone()))
        .collect();
    let has_choice = vectors.len() > 1;
    let mut menu = menu;
    for (vector, name) in &vectors {
        let label = if has_choice { tr!("Find similar by %{name}", name) } else { tr!("Find similar") };
        let (view, vector) = (view.clone(), *vector);
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
            _ = view.update(cx, |view, cx| view.show_similar(row, vector, window, cx));
        }));
    }
    let menu = if vectors.is_empty() { menu } else { menu.separator() };
    outline::fill_row_menu(menu, grid, row, cx)
}

fn fill_field_menu(menu: PopupMenu, grid: &Entity<Table>, field: &Field, cx: &App) -> PopupMenu {
    let label = if field.column.is_some() { tr!("Edit value") } else { tr!("Show value") };
    let menu = if field.is_branch && field.column.is_none() {
        menu
    } else {
        let (grid, field) = (grid.clone(), field.clone());
        menu.item(
            PopupMenuItem::new(label).on_click(move |_, window, cx| open_field(&grid, &field, window, cx)),
        )
    };
    let filter = {
        let grid = grid.read(cx).delegate();
        field.own_column(grid).and_then(|column| grid.filter_for(field.row, column))
    };
    let menu = match filter {
        Some(filter) => {
            let label =
                tr!("Show only %{many} with this value", many = tr!(grid.read(cx).delegate().words().many));
            let grid = grid.clone();
            menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                grid.update(cx, |_, cx| cx.emit(filter.clone()));
            }))
        }
        None => menu,
    };
    let copy = |label: String, text: SharedString| {
        PopupMenuItem::new(label).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        })
    };
    let menu = menu.separator().item(copy(tr!("Copy path"), field.path.clone()));
    if field.is_branch { menu } else { menu.item(copy(tr!("Copy value"), field.text.clone())) }
}

/// On the line of a vector.
fn render_similar_button(
    index: usize,
    line: &Line,
    grid: &Entity<Table>,
    view: &WeakEntity<Documents>,
    cx: &App,
) -> Option<Button> {
    let Line::Field(field) = line else { return None };
    let columns = &grid.read(cx).delegate().columns;
    let vector = columns.iter().position(|column| is_vector(column) && column.name == field.path.as_ref())?;
    let (view, row) = (view.clone(), field.row);
    let button = Button::new(("find-similar", index)).ghost().xsmall().label(tr!("Find similar"));
    Some(button.on_click(move |_, window, cx| {
        _ = view.update(cx, |view, cx| view.show_similar(row, vector, window, cx));
    }))
}

fn render_line(line: &Line, grid: &Entity<Table>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let mono = cx.theme().mono_font_family.clone();
    let content = h_flex().flex_1().min_w_0().gap_2();
    match line {
        Line::Document { row } => {
            let grid = grid.read(cx).delegate();
            let name = div().flex_shrink_0().max_w(relative(0.5)).truncate().font_medium();
            let content = content
                .font_family(mono)
                .child(name.child(name_of(grid, *row)))
                .child(div().flex_1().min_w_0().truncate().text_color(muted).child(summary_of(grid, *row)));
            outline::mark_changes(content, grid, *row, cx)
        }
        Line::Field(field) => {
            let grid = grid.read(cx).delegate();
            let is_edited = field.edited_column(grid).is_some();
            let mut text = String::new();
            push_cell(&mut text, &field.shown_text(grid));
            let color = if field.is_branch { theme::faint() } else { theme::value(field.kind, cx) };
            let value = div().flex_1().min_w_0().truncate().text_color(color).child(text);
            let value = if is_edited { value.bg(theme::number().opacity(0.14)) } else { value };
            let kind = div().flex_shrink_0().text_color(theme::faint()).child(field.kind);
            let content = content
                .font_family(mono)
                .child(div().flex_shrink_0().max_w(relative(0.5)).truncate().child(field.name.clone()))
                .child(value)
                .child(kind);
            outline::mark_changes(content, grid, field.row, cx)
        }
        Line::Note { text, is_problem } => {
            content.text_color(if *is_problem { cx.theme().danger } else { muted }).child(text.clone())
        }
        Line::Waiting => content.child(Spinner::new().xsmall()),
    }
}

/// The document's own id, which every engine here puts first.
fn name_of(grid: &Grid, row: usize) -> String {
    grid.text(row, 0)
}

/// The same after loading again, so an open document stays open.
fn document_line(grid: &Grid, row: usize) -> SharedString {
    format!("document\u{1f}{}", name_of(grid, row)).into()
}

/// The first values on one line, such as "name: Ada, city: Berlin".
fn summary_of(grid: &Grid, row: usize) -> String {
    let mut summary = String::new();
    for column in 1..grid.column_count() {
        // Whole documents and vectors only repeat the other columns, or say nothing.
        let info = &grid.columns[column];
        if grid.stand_in(row, column).is_some() || info.data_type == PAYLOAD_TYPE || is_vector(info) {
            continue;
        }
        if !summary.is_empty() {
            summary.push_str(", ");
        }
        summary.push_str(grid.column_name(column));
        summary.push_str(": ");
        push_cell(&mut summary, &grid.text(row, column));
        if summary.chars().count() > MAX_SUMMARY_CHARS {
            break;
        }
    }
    summary
}

struct Outline<'a> {
    grid: &'a Grid,
    toggled: &'a BTreeMap<SharedString, bool>,
    lines: HashMap<SharedString, Line>,
}

/// Where a value stands in its document.
struct Place<'a> {
    line: &'a SharedString,
    row: usize,
    /// Empty for the document itself.
    path: &'a str,
    /// See `Field::column`.
    column: Option<usize>,
}

impl Outline<'_> {
    fn fields_of(&mut self, line: &SharedString, row: usize, reading: &Reading) -> Vec<TreeItem> {
        match reading {
            Reading::Waiting { .. } => vec![self.single(line, &tr!("Reading"), Line::Waiting)],
            Reading::Failed(error) => vec![self.note(line, error.clone(), true)],
            Reading::Read(document) => self.children(document, &Place { line, row, path: "", column: None }),
        }
    }

    fn children(&mut self, node: &Node, place: &Place) -> Vec<TreeItem> {
        let mut items = Vec::new();
        match node {
            Node::Value { .. } => {}
            Node::Fields(fields) => {
                for (name, value) in fields.iter().take(MAX_CHILDREN) {
                    items.push(self.child(name, value, place));
                }
            }
            Node::List(values) => {
                for (index, value) in values.iter().enumerate().take(MAX_CHILDREN) {
                    items.push(self.child(&index.to_string(), value, place));
                }
            }
        }
        if let Some(left_out) = node.len().checked_sub(MAX_CHILDREN).filter(|count| *count > 0) {
            items.push(self.note(place.line, tr!("%{left_out} more are not shown here", left_out), false));
        }
        items
    }

    fn child(&mut self, name: &str, value: &Node, parent: &Place) -> TreeItem {
        let line = SharedString::from(format!("{}\u{1f}{name}", parent.line));
        let path = if parent.path.is_empty() { name.to_owned() } else { format!("{}.{name}", parent.path) };
        let column = if parent.path.is_empty() { self.own_column(name) } else { self.column_inside(parent) };
        let is_branch = !matches!(value, Node::Value { .. });
        let (kind, text) = match value {
            Node::Value { kind, text } => (*kind, text.clone()),
            Node::Fields(fields) => ("object", counted(fields.len(), "field", "fields")),
            Node::List(items) => ("array", counted(items.len(), "item", "items")),
        };
        let field = Field {
            row: parent.row,
            name: name.to_owned().into(),
            path: path.clone().into(),
            column,
            kind,
            text: text.into(),
            is_branch,
        };
        self.lines.insert(line.clone(), Line::Field(field));
        let starts_open = matches!(value, Node::Fields(fields) if fields.len() <= MAX_FIELDS_OPEN);
        let is_open = self.toggled.get(&line).copied().unwrap_or(starts_open);
        let place = Place { line: &line, row: parent.row, path: &path, column };
        // One document can hold more values than anyone opens.
        let children = if is_open { self.children(value, &place) } else { Vec::new() };
        TreeItem::new(line.clone(), name.to_owned())
            .folder(!value.is_empty())
            .children(children)
            .expanded(is_open)
    }

    /// The column of a field that stands directly in the document. None where nothing can be changed, because the
    /// document that was just read says more than the row.
    fn own_column(&self, name: &str) -> Option<usize> {
        let is_editable = matches!(self.grid.editing.access, Some(Access::Editable(_)));
        let column = self.grid.columns.iter().position(|column| column.name == name)?;
        is_editable.then_some(column)
    }

    /// A payload is changed as a whole. Other nested values are not changed here.
    fn column_inside(&self, parent: &Place) -> Option<usize> {
        parent.column.filter(|column| self.grid.columns[*column].data_type == PAYLOAD_TYPE)
    }

    fn note(&mut self, parent: &SharedString, text: String, is_problem: bool) -> TreeItem {
        let label = text.clone();
        self.single(parent, &label, Line::Note { text: text.into(), is_problem })
    }

    fn single(&mut self, parent: &SharedString, label: &str, line: Line) -> TreeItem {
        let id = SharedString::from(format!("{parent}\u{1f}\u{1f}note"));
        self.lines.insert(id.clone(), line);
        TreeItem::new(id, label.to_owned())
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{BTreeMap, Grid, HashMap, Line, MAX_CHILDREN, Node, Outline, Reading, SharedString};

    #[test]
    fn a_document_becomes_one_line_per_value() {
        let grid = Grid::default();
        let line = SharedString::from("document");
        let toggled = BTreeMap::from([(format!("{line}\u{1f}many").into(), true)]);
        let mut outline = Outline { grid: &grid, toggled: &toggled, lines: HashMap::new() };
        let many: Vec<usize> = (0..MAX_CHILDREN + 3).collect();
        let document = Node::of_json(json!({"name": "Ada", "address": {"city": "Berlin"}, "many": many}));
        let items = outline.fields_of(&line, 0, &Reading::Read(document));

        let shown: Vec<_> = items.iter().map(|item| (item.label.as_ref(), item.is_expanded())).collect();
        assert_eq!(shown, [("name", false), ("address", true), ("many", true)]);
        let Some(Line::Field(city)) = outline.lines.get(&items[1].children[0].id) else { panic!() };
        assert_eq!((city.path.as_ref(), city.text.as_ref(), city.kind), ("address.city", "Berlin", "string"));
        let last = items[2].children.last().unwrap();
        assert_eq!(
            (items[2].children.len(), last.label.as_ref()),
            (MAX_CHILDREN + 1, "3 more are not shown here")
        );
    }
}
