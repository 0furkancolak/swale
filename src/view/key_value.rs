//! What one Redis key holds: text as text, and everything else as a list in the columns of its type.
//!
//! Changes go through the grid, which reads the whole value again, compares it and asks before it saves. Only text,
//! hashes and the time to live can be changed so. The other types are read only here and say so.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState},
        label::Label,
        spinner::Spinner,
        table::TableState,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    editing,
    format::{format_bytes, format_seconds, group_thousands, indent_json},
    grid::{Grid, data_table, new_grid_state, replace_grid},
    grid_menu::grid_scope,
    key_tree::{KEY_COLUMN, KIND_COLUMN, SIZE_COLUMN, TTL_COLUMN, VALUE_COLUMN, kind_label},
    parts::{bar, error_text, message, retry_button},
    value_editor::{editor_of, is_json},
};
use crate::{
    db::{
        redis::content::{Items, KeyContent},
        words::Words,
    },
    runtime, theme,
};

type Table = TableState<Grid>;

pub struct KeyValue {
    /// Of all keys.
    grid: Entity<Table>,
    shown: Option<Shown>,
    /// Kept for every key, because its table state is not worth making again.
    items: Entity<Table>,
}

struct Shown {
    row: usize,
    name: String,
    kind: String,
    content: Content,
}

enum Content {
    Reading {
        _task: Task<()>,
    },
    Text {
        editor: Entity<EditorState>,
        is_cut: bool,
    },
    Items {
        total: u64,
        next: Option<String>,
        /// The next page on its way.
        more: Option<Task<()>>,
        error: Option<String>,
    },
    Failed(String),
}

impl KeyValue {
    pub fn new(grid: Entity<Table>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let items = cx.new(|cx| new_grid_state(window, cx));
        Self { grid, shown: None, items }
    }

    /// Reads the key again, also when it is shown already: its row was just loaded or saved.
    pub fn show(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = row.map(|row| {
            let grid = self.grid.read(cx).delegate();
            let (name, kind) = (grid.text(row, KEY_COLUMN), grid.text(row, KIND_COLUMN));
            let content = self.read(name.clone(), kind.clone(), None, window, cx);
            Shown { row, name, kind, content: Content::Reading { _task: content } }
        });
        cx.notify();
    }

    fn read(
        &self,
        name: String,
        kind: String,
        start: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let server = self.grid.read(cx).delegate().source.as_ref().map(|source| source.server.clone());
        let is_first_page = start.is_none();
        let content = runtime::spawn(cx, async move {
            let server = server.ok_or_else(|| anyhow::anyhow!(said!("There is no connection")))?;
            server.key_content(&name, &kind, start.as_deref()).await
        });
        cx.spawn_in(window, async move |view, cx| {
            let content = content.await;
            _ = view.update_in(cx, |view, window, cx| {
                if is_first_page {
                    view.finish_first_page(content, window, cx);
                } else {
                    view.finish_next_page(content, cx);
                }
                cx.notify();
            });
        })
    }

    fn finish_first_page(
        &mut self,
        content: anyhow::Result<KeyContent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = &mut self.shown else { return };
        shown.content = match content {
            Ok(KeyContent::Text { text, is_cut }) => {
                let text = if is_json(&text) { indent_json(&text) } else { text };
                Content::Text { editor: editor_of(text, window, cx), is_cut }
            }
            Ok(KeyContent::Items(Items { page, total, next })) => {
                replace_grid(&self.items, Grid::of_result(page, cx), cx);
                Content::Items { total, next, more: None, error: None }
            }
            Err(error) => Content::Failed(format!("{error:#}")),
        };
    }

    fn finish_next_page(&mut self, content: anyhow::Result<KeyContent>, cx: &mut Context<Self>) {
        let Some(Shown { content: Content::Items { next, more, error, .. }, .. }) = &mut self.shown else {
            return;
        };
        *more = None;
        match content {
            Ok(KeyContent::Items(items)) => {
                *next = items.next;
                self.items.update(cx, |table, cx| {
                    table.delegate_mut().add_rows(&items.page.rows);
                    cx.notify();
                });
            }
            Ok(KeyContent::Text { .. }) => *error = Some(tr!("The type of this key changed. Reload it")),
            Err(problem) => *error = Some(format!("{problem:#}")),
        }
    }

    fn load_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else { return };
        let Content::Items { next: Some(next), more: None, .. } = &shown.content else { return };
        let task = self.read(shown.name.clone(), shown.kind.clone(), Some(next.clone()), window, cx);
        if let Some(Shown { content: Content::Items { more, error, .. }, .. }) = &mut self.shown {
            (*more, *error) = (Some(task), None);
        }
        cx.notify();
    }

    fn edit(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.shown.as_ref().map(|shown| shown.row) else { return };
        self.grid.update(cx, |table, cx| editing::open_from_form(table, row, column, window, cx));
    }

    fn render_header(&self, shown: &Shown, cx: &mut Context<Self>) -> Div {
        let grid = self.grid.read(cx).delegate();
        let muted = cx.theme().muted_foreground;
        let size = grid.text(shown.row, SIZE_COLUMN).parse().map(format_bytes).unwrap_or_default();
        let facts = format!("{}, {size}", kind_label(&shown.kind));
        let is_ttl_edited = grid.is_edited(shown.row, TTL_COLUMN);
        let ttl = match grid.text(shown.row, TTL_COLUMN).parse() {
            Ok(seconds) => tr!("Expires in %{time}", time = format_seconds(seconds)),
            Err(_) => tr!("Never expires"),
        };
        let ttl = Button::new("key-ttl")
            .ghost()
            .xsmall()
            .label(ttl)
            .tooltip(tr!("Change when this key expires"))
            .when(is_ttl_edited, |this| this.text_color(theme::number()))
            .on_click(cx.listener(|view, _, window, cx| view.edit(TTL_COLUMN, window, cx)));
        let edit = if matches!(shown.kind.as_str(), "string" | "hash") {
            Button::new("edit-key")
                .ghost()
                .small()
                .icon(IconName::Pencil)
                .tooltip(tr!("Edit the value"))
                .on_click(cx.listener(|view, _, window, cx| view.edit(VALUE_COLUMN, window, cx)))
                .into_any_element()
        } else {
            let reason = tr!("Change a %{kind} with its commands in a query", kind = kind_label(&shown.kind));
            h_flex()
                .id("key-read-only")
                .flex_shrink_0()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(Icon::new(IconName::Lock).xsmall())
                .child(Label::new(tr!("Read only")).id("read-only"))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(reason.clone()).build(window, cx)
                })
                .into_any_element()
        };
        let name = Label::new(shown.name.clone())
            .id("key-name")
            .selectable(true)
            .min_w_0()
            .truncate()
            .font_medium()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone());
        bar(cx)
            .child(div().flex_1().min_w_0().child(name))
            .child(div().flex_shrink_0().text_xs().text_color(muted).child(facts))
            .child(ttl)
            .child(edit)
    }

    fn render_content(&self, shown: &Shown, cx: &mut Context<Self>) -> AnyElement {
        // What was typed counts from here on, although the server does not have it yet.
        let grid = self.grid.read(cx).delegate();
        if grid.is_edited(shown.row, VALUE_COLUMN) {
            let text = Label::new(grid.text(shown.row, VALUE_COLUMN))
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone());
            return div()
                .id("edited-value")
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .bg(theme::number().opacity(0.14))
                .child(text)
                .into_any_element();
        }
        match &shown.content {
            Content::Reading { .. } => {
                h_flex().size_full().justify_center().child(Spinner::new().small()).into_any_element()
            }
            Content::Text { editor, is_cut } => {
                let text = Editor::new(editor)
                    .aria_label(tr!("Value"))
                    .readonly(true)
                    .appearance(false)
                    .h_full()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone());
                let hint = is_cut.then(|| foot(cx).child(tr!("Only the start is shown")));
                v_flex()
                    .size_full()
                    .child(div().flex_1().min_h_0().child(text))
                    .children(hint)
                    .into_any_element()
            }
            Content::Items { total, next, more, error } => {
                let items = grid_scope(&self.items, cx).flex_1().min_h_0().child(data_table(&self.items, cx));
                let loaded = self.items.read(cx).delegate().row_count();
                let words = words_for(&shown.kind);
                let count = if next.is_some() {
                    tr!(
                        "%{loaded} of %{total} %{many}",
                        loaded = group_thousands(loaded as u64),
                        total = group_thousands(*total),
                        many = tr!(words.many)
                    )
                } else {
                    format!("{} {}", group_thousands(loaded as u64), words.for_count(loaded as u64))
                };
                let more = next.is_some().then(|| {
                    Button::new("load-more-items")
                        .ghost()
                        .xsmall()
                        .label(tr!("Load more"))
                        .loading(more.is_some())
                        .on_click(cx.listener(|view, _, window, cx| view.load_more(window, cx)))
                });
                let error = error.clone().map(|error| error_text("items-error", error, cx));
                v_flex()
                    .size_full()
                    .child(items)
                    .child(foot(cx).child(Label::new(count).id("item-count")).children(more).children(error))
                    .into_any_element()
            }
            Content::Failed(error) => {
                let row = shown.row;
                let retry =
                    cx.listener(move |view, _: &ClickEvent, window, cx| view.show(Some(row), window, cx));
                message(tr!("This key could not be read"), error.clone(), cx)
                    .child(retry_button(retry))
                    .into_any_element()
            }
        }
    }
}

impl Render for KeyValue {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.shown {
            Some(shown) => {
                let header = self.render_header(shown, cx);
                let content = self.render_content(shown, cx);
                v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(content))
            }
            None => message(tr!("No key selected"), tr!("Choose a key to see what it holds."), cx),
        };
        div().size_full().border_l_1().border_color(cx.theme().border).child(content)
    }
}

fn foot(cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .h_8()
        .px_3()
        .gap_3()
        .border_t_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
}

fn words_for(kind: &str) -> Words {
    match kind {
        "hash" => Words { one: "field", many: "fields" },
        "list" => Words { one: "item", many: "items" },
        "stream" => Words { one: "entry", many: "entries" },
        _ => Words { one: "member", many: "members" },
    }
}
