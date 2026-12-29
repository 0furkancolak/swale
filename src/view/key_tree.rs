//! The keys of Redis as a tree: "user:1" and "user:2" stand under "user:". What the chosen key holds is beside it.

use std::{
    collections::{BTreeMap, HashMap},
    rc::Rc,
};

use gpui_kit::{
    base::{TreeEvent, TreeItem, TreeState},
    component::{
        ActiveTheme as _, h_flex,
        list::ListItem,
        menu::PopupMenuItem,
        resizable::{h_resizable, resizable_panel},
        table::TableState,
        tree::tree,
    },
    *,
};

use super::{
    format::format_seconds,
    grid::{EditCell, Grid, ShowValue, Version},
    key_value::KeyValue,
    outline::{self, Follower, KEY_CONTEXT, MORE},
};
use crate::theme;

/// shortcut: keys that are grouped by another character stay a flat list, upgrade with a choice when people name
/// them so.
const SEPARATOR: char = ':';
/// With so few keys every folder starts open.
const MAX_KEYS_ALL_OPEN: usize = 40;

/// The places of the columns that `Redis::open_table` returns.
pub const KEY_COLUMN: usize = 0;
pub const KIND_COLUMN: usize = 1;
pub const TTL_COLUMN: usize = 2;
pub const SIZE_COLUMN: usize = 3;
pub const VALUE_COLUMN: usize = 4;

type Table = TableState<Grid>;

/// The person wants to see every key that starts like this, also the ones that are not loaded.
pub struct ShowPrefix(pub String);

impl EventEmitter<ShowPrefix> for KeyTree {}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    Folder { prefix: String, count: usize },
    Key { row: usize, folder_length: usize },
}

impl Line {
    fn spoken(&self, grid: &Grid) -> String {
        match self {
            Self::Folder { prefix, count } => {
                format!("{prefix}, {}", outline::counted(*count, grid.has_next_page(), grid.words()))
            }
            Self::Key { row, .. } => {
                format!("{}, {}", grid.text(*row, KEY_COLUMN), kind_label(&grid.text(*row, KIND_COLUMN)))
            }
        }
    }
}

pub struct KeyTree {
    grid: Entity<Table>,
    tree: Entity<TreeState>,
    lines: Rc<HashMap<SharedString, Line>>,
    /// Which folders the person opened or closed. The others are as they start.
    toggled: BTreeMap<SharedString, bool>,
    selected: Option<SharedString>,
    follower: Follower,
    /// Of the rows that the tree was built from.
    version: Option<Version>,
    value: Entity<KeyValue>,
    _subscriptions: [Subscription; 3],
}

impl Focusable for KeyTree {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.tree.focus_handle(cx)
    }
}

impl KeyTree {
    pub fn new(grid: Entity<Table>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let value = cx.new(|cx| KeyValue::new(grid.clone(), window, cx));
        let subscriptions = [
            cx.observe_in(&grid, window, |view, _, window, cx| view.follow_grid(window, cx)),
            cx.observe_in(&tree, window, |view, _, window, cx| view.follow_tree(window, cx)),
            cx.subscribe(&tree, |view, _, event: &TreeEvent, _| {
                let (folder, is_open) = match event {
                    TreeEvent::Expanded(folder) => (folder, true),
                    TreeEvent::Collapsed(folder) => (folder, false),
                };
                view.toggled.insert(folder.clone(), is_open);
            }),
        ];
        let mut view = Self {
            grid,
            tree,
            lines: Rc::default(),
            toggled: BTreeMap::new(),
            selected: None,
            follower: Follower::default(),
            version: None,
            value,
            _subscriptions: subscriptions,
        };
        view.follow_grid(window, cx);
        view
    }

    fn follow_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let version = self.grid.read(cx).delegate().version();
        if self.version != Some(version) {
            let is_only_longer = self.version.is_some_and(|before| before.replaced == version.replaced);
            self.version = Some(version);
            self.build(cx);
            if !is_only_longer {
                self.show_value(window, cx);
            }
        }
        if let Some(row) = self.follower.moved_row(&self.grid, cx) {
            let line = self.grid.read(cx).delegate().text(row, KEY_COLUMN);
            let line = key_line(&line);
            self.tree.update(cx, |tree, cx| {
                tree.reveal_item(&line, ScrollStrategy::Center, cx);
                let index = tree.index_of(&line);
                tree.set_selected_index(index, cx);
            });
        }
        cx.notify();
    }

    fn follow_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = outline::selected_line(&self.tree, cx);
        if selected == self.selected {
            return;
        }
        self.selected = selected;
        self.show_value(window, cx);
    }

    /// Of the chosen key, or of none when a folder is chosen.
    fn show_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.selected.as_ref().and_then(|line| match self.lines.get(line) {
            Some(Line::Key { row, .. }) => Some(*row),
            _ => None,
        });
        self.follower.select_row(&self.grid, row, cx);
        self.value.update(cx, |value, cx| value.show(row, window, cx));
        cx.notify();
    }

    fn build(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        let keys = (0..grid.row_count()).map(|row| Key { row, name: grid.text(row, KEY_COLUMN) });
        let mut outline = Outline { toggled: &self.toggled, starts_open: false, lines: HashMap::new() };
        let mut items = outline.of_keys(keys.collect());
        if grid.has_next_page() {
            items.push(TreeItem::new(MORE, tr!("Load more")));
        }
        self.lines = Rc::new(outline.lines);
        outline::set_items(&self.tree, items, self.selected.as_ref(), cx);
    }

    /// Enter and Space on the selected line.
    fn open_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(line) = &self.selected else { return };
        if line == MORE {
            return outline::load_more(&self.grid, cx);
        }
        match self.lines.get(line) {
            Some(Line::Key { row, .. }) => {
                let row = *row;
                self.grid.update(cx, |table, cx| {
                    super::editing::show_value(table, row, VALUE_COLUMN, window, cx);
                });
            }
            Some(Line::Folder { .. }) => {
                window.dispatch_action(Box::new(base::actions::Confirm { secondary: false }), cx);
            }
            None => {}
        }
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (lines, grid) = (self.lines.clone(), self.grid.clone());
        let (menu_lines, menu_grid) = (self.lines.clone(), self.grid.clone());
        let view = cx.weak_entity();
        tree(&self.tree, move |index, entry, _, _, cx| {
            if entry.item().id == MORE {
                return outline::more_line(index, &grid, cx);
            }
            let Some(line) = lines.get(&entry.item().id) else {
                return ListItem::new(("outline-row", index));
            };
            let content = render_line(line, grid.read(cx).delegate(), cx);
            let spoken = line.spoken(grid.read(cx).delegate());
            outline::line(index, entry, spoken, content, cx)
        })
        .context_menu(move |_, entry, menu, _, cx| match menu_lines.get(&entry.item().id) {
            Some(Line::Key { row, .. }) => {
                let name = menu_grid.read(cx).delegate().text(*row, KEY_COLUMN);
                let copy = PopupMenuItem::new(tr!("Copy name")).on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(name.clone()));
                });
                outline::fill_row_menu(menu.item(copy), &menu_grid, *row, cx)
            }
            Some(Line::Folder { prefix, .. }) => {
                let (view, prefix) = (view.clone(), prefix.clone());
                let label = tr!("Show only %{prefix}*", prefix);
                menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    _ = view.update(cx, |_, cx| cx.emit(ShowPrefix(pattern_of(&prefix))));
                }))
            }
            None => menu,
        })
    }
}

impl Render for KeyTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.lines.is_empty() && !self.grid.read(cx).delegate().has_next_page();
        if is_empty {
            return outline::render_nothing(&self.grid, cx).into_any_element();
        }
        let keys = div()
            .id("outline")
            .size_full()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|view, _: &EditCell, window, cx| view.open_line(window, cx)))
            .on_action(cx.listener(|view, _: &ShowValue, window, cx| view.open_line(window, cx)))
            .child(self.render_tree(cx));
        h_resizable("key-panes")
            .child(resizable_panel().size(px(380.)).size_range(px(220.)..px(900.)).child(keys))
            .child(resizable_panel().child(self.value.clone()))
            .into_any_element()
    }
}

fn render_line(line: &Line, grid: &Grid, cx: &App) -> Div {
    let faint = theme::faint();
    let mono = cx.theme().mono_font_family.clone();
    let content = h_flex().flex_1().min_w_0().gap_3();
    match line {
        Line::Folder { prefix, count } => {
            let count = outline::counted(*count, grid.has_next_page(), grid.words());
            content
                .child(div().flex_1().min_w_0().truncate().font_family(mono).child(prefix.clone()))
                .child(div().flex_shrink_0().text_color(faint).child(count))
        }
        Line::Key { row, folder_length } => {
            let name = grid.text(*row, KEY_COLUMN);
            let (folder, rest) = name.split_at_checked(*folder_length).unwrap_or(("", &name));
            // The start is the same in the whole folder, so that is what gives way when there is no room.
            let name = h_flex()
                .flex_1()
                .min_w_0()
                .font_family(mono)
                .child(div().min_w_0().truncate().text_color(faint).child(folder.to_owned()))
                .child(div().flex_shrink_0().max_w_full().truncate().child(rest.to_owned()));
            let expires = grid.text(*row, TTL_COLUMN).parse().ok().map(format_seconds).unwrap_or_default();
            let detail = |width: f32| div().flex_shrink_0().w(px(width)).text_right().text_color(faint);
            let content = content
                .child(name)
                .child(detail(48.).child(expires))
                .child(detail(48.).child(kind_label(&grid.text(*row, KIND_COLUMN)).to_owned()));
            outline::mark_changes(content, grid, *row, cx)
        }
    }
}

/// The server's short name for a sorted set says nothing to most people.
pub fn kind_label(kind: &str) -> &str {
    if kind == "zset" { "sorted" } else { kind }
}

/// Matches exactly the keys that start like this.
fn pattern_of(prefix: &str) -> String {
    let mut pattern = String::new();
    for character in prefix.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('*');
    pattern
}

fn key_line(name: &str) -> SharedString {
    format!("key\u{1f}{name}").into()
}

fn folder_line(prefix: &str) -> SharedString {
    format!("folder\u{1f}{prefix}").into()
}

struct Key {
    row: usize,
    name: String,
}

struct Outline<'a> {
    toggled: &'a BTreeMap<SharedString, bool>,
    starts_open: bool,
    lines: HashMap<SharedString, Line>,
}

impl Outline<'_> {
    fn of_keys(&mut self, mut keys: Vec<Key>) -> Vec<TreeItem> {
        self.starts_open = keys.len() <= MAX_KEYS_ALL_OPEN;
        keys.sort_by(|one, other| sorting_parts(&one.name).cmp(sorting_parts(&other.name)));
        self.level(&keys, 0)
    }

    /// `folder_length` is how much of every name the folders above already say.
    fn level(&mut self, keys: &[Key], folder_length: usize) -> Vec<TreeItem> {
        let mut items = Vec::new();
        for group in keys.chunk_by(|one, other| {
            let part = next_part(&one.name, folder_length);
            part.is_some() && part == next_part(&other.name, folder_length)
        }) {
            // A folder around a single key would only cost a click.
            if let [key] = group {
                items.push(self.key(key, folder_length));
                continue;
            }
            let mut prefix_length = folder_length;
            // Folders that hold nothing but one other folder are drawn as one.
            while let Some(part) = shared_part(group, prefix_length) {
                prefix_length += part.len();
            }
            if prefix_length == folder_length {
                items.extend(group.iter().map(|key| self.key(key, folder_length)));
                continue;
            }
            let prefix = group[0].name[..prefix_length].to_owned();
            let id = folder_line(&prefix);
            let is_open = self.toggled.get(&id).copied().unwrap_or(self.starts_open);
            let children = self.level(group, prefix_length);
            items.push(TreeItem::new(id.clone(), prefix.clone()).children(children).expanded(is_open));
            self.lines.insert(id, Line::Folder { prefix, count: group.len() });
        }
        items
    }

    fn key(&mut self, key: &Key, folder_length: usize) -> TreeItem {
        let id = key_line(&key.name);
        self.lines.insert(id.clone(), Line::Key { row: key.row, folder_length });
        TreeItem::new(id, key.name.clone())
    }
}

/// The part after the folders, with its separator. None when the rest of the name is no folder.
fn next_part(name: &str, folder_length: usize) -> Option<&str> {
    let rest = &name[folder_length..];
    let end = rest.find(SEPARATOR)? + SEPARATOR.len_utf8();
    // A name that ends with the separator is a key and not its own folder.
    (end < rest.len()).then(|| &rest[..end])
}

fn shared_part(keys: &[Key], folder_length: usize) -> Option<&str> {
    let part = next_part(&keys.first()?.name, folder_length)?;
    keys.iter().all(|key| next_part(&key.name, folder_length) == Some(part)).then_some(part)
}

/// Numbers in their own order, so that "user:9" comes before "user:10", and before words.
fn sorting_parts(name: &str) -> impl Iterator<Item = (u64, &str)> {
    name.split(SEPARATOR).map(|part| (part.parse().unwrap_or(u64::MAX), part))
}

#[cfg(test)]
mod tests {
    use super::{BTreeMap, HashMap, Key, Outline, TreeItem, pattern_of};

    fn lines(items: &[TreeItem]) -> Vec<String> {
        let line = |item: &TreeItem| {
            let children = lines(&item.children).into_iter().map(|line| format!(" {line}"));
            std::iter::once(item.label.to_string()).chain(children).collect::<Vec<_>>()
        };
        items.iter().flat_map(line).collect()
    }

    fn outline_of(names: &[&str]) -> Vec<String> {
        let toggled = BTreeMap::new();
        let mut outline = Outline { toggled: &toggled, starts_open: false, lines: HashMap::new() };
        let keys = names.iter().enumerate().map(|(row, name)| Key { row, name: (*name).to_owned() });
        lines(&outline.of_keys(keys.collect()))
    }

    #[test]
    fn keys_with_the_same_start_share_a_folder() {
        assert_eq!(
            outline_of(&["user:10", "plain", "user:9", "cart:1", "app:eu:a:1", "app:eu:a:2"]),
            ["app:eu:a:", " app:eu:a:1", " app:eu:a:2", "cart:1", "plain", "user:", " user:9", " user:10"]
        );
    }

    #[test]
    fn odd_names_are_keys_of_their_own() {
        assert_eq!(
            outline_of(&["", ":", "a:", "a:b", "a", "ğ:1", "ğ:2", "x::1", "x::2"]),
            ["", ":", "a", "a:", "a:b", "x::", " x::1", " x::2", "ğ:", " ğ:1", " ğ:2"]
        );
    }

    #[test]
    fn a_folder_becomes_a_pattern_that_matches_only_it() {
        assert_eq!(pattern_of("user:[1]*:"), r"user:\[1\]\*:*");
    }
}
