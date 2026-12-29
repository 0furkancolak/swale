//! Sizes and maintenance, extensions, and the settings of the server.

use std::sync::Arc;

use anyhow::Result;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        label::Label,
        spinner::Spinner,
        table::{TableEvent, TableState},
        v_flex,
    },
    *,
};

use super::{
    super::{
        grid::{Grid, data_table, new_grid_state, replace_grid},
        parts::{bar, message},
    },
    propose, text_field, text_of,
};
use crate::{
    admin::maintenance::{self, Action, Extension},
    db::{QueryResult, Row, Server},
    runtime,
};

/// What a screen that reads something once shows meanwhile.
pub(in crate::view) enum Loading {
    Reading(#[allow(dead_code, reason = "dropping it ends the reading")] Task<()>),
    Done,
    Failed(String),
}

impl Loading {
    /// None when there is something to show.
    pub fn render(&self, cx: &App) -> Option<AnyElement> {
        match self {
            Self::Reading(_) => {
                Some(h_flex().size_full().justify_center().child(Spinner::new()).into_any_element())
            }
            Self::Done => None,
            Self::Failed(error) => {
                Some(message(tr!("This could not be read"), error.clone(), cx).into_any_element())
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Tables,
    Indexes,
}

pub struct SizesView {
    server: Arc<Server>,
    shown: Shown,
    grid: Entity<TableState<Grid>>,
    /// The table of the selected row, with its schema.
    chosen: Option<(String, String)>,
    version: u32,
    loading: Loading,
    _selection: Subscription,
}

impl SizesView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let grid = cx.new(|cx| new_grid_state(window, cx));
        let selection = cx.subscribe(&grid, |view: &mut Self, _, event, cx| {
            if let TableEvent::SelectCell(row, _) = event {
                view.choose(*row, cx);
            }
        });
        let mut view = Self {
            server,
            shown: Shown::Tables,
            grid,
            chosen: None,
            version: 0,
            loading: Loading::Done,
            _selection: selection,
        };
        view.read(cx);
        view
    }

    fn choose(&mut self, row: usize, cx: &mut Context<Self>) {
        let grid = self.grid.read(cx).delegate();
        self.chosen = Some((grid.text(row, 0), grid.text(row, 1)));
        cx.notify();
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let (server, shown) = (self.server.clone(), self.shown);
        let read = runtime::spawn(cx, async move {
            let (version, _) = crate::transfer::tools::version(&server).await?;
            let sizes = match shown {
                Shown::Tables => maintenance::table_sizes(&server).await?,
                Shown::Indexes => maintenance::index_sizes(&server).await?,
            };
            Ok((version, sizes))
        });
        self.chosen = None;
        self.loading = Loading::Reading(cx.spawn(async move |view, cx| {
            let read = read.await;
            _ = view.update(cx, |view, cx| {
                view.loading = match read {
                    Ok((version, sizes)) => {
                        view.version = version;
                        replace_grid(&view.grid, Grid::of_result(with_readable_sizes(sizes), cx), cx);
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn maintain(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some((schema, table)) = self.chosen.clone() else { return };
        let steps = maintenance::maintain(self.server.engine(), self.version, action, &schema, &table);
        let Ok(steps) = steps else { return };
        let view = cx.weak_entity();
        propose(&self.server, steps, Some(table), window, cx, move |_, _, cx| {
            _ = view.update(cx, |view, cx| view.read(cx));
        });
    }
}

impl Render for SizesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown =
            [(Shown::Tables, tr!("Tables")), (Shown::Indexes, tr!("Indexes"))].map(|(shown, label)| {
                Button::new(label.clone()).label(label).selected(self.shown == shown).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.shown = shown;
                        view.read(cx);
                    },
                ))
            });
        let has_choice = self.chosen.is_some();
        let actions = Action::all(self.server.engine()).iter().map(|action| {
            Button::new(action.label())
                .ghost()
                .small()
                .label(action.label())
                .tooltip(action.purpose())
                .disabled(!has_choice)
                .on_click(cx.listener(|view, _, window, cx| view.maintain(*action, window, cx)))
        });
        let hint = match &self.chosen {
            Some((schema, table)) => format!("{schema}.{table}"),
            None => tr!("Choose a table"),
        };
        let header = bar(cx)
            .child(ButtonGroup::new("sizes-of").outline().small().children(shown))
            .child(div().flex_1())
            .child(div().text_color(cx.theme().muted_foreground).child(hint))
            .children(actions);
        let content = self
            .loading
            .render(cx)
            .unwrap_or_else(|| div().size_full().child(data_table(&self.grid, cx)).into_any_element());
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(content))
    }
}

/// Turns columns called `..._bytes` into sizes a person can compare, and leaves the order as it is.
fn with_readable_sizes(mut sizes: QueryResult) -> QueryResult {
    for (index, column) in sizes.columns.iter_mut().enumerate() {
        let Some(name) = column.name.strip_suffix("bytes") else { continue };
        let name = name.trim_end_matches('_');
        column.name = if name.is_empty() { "size".into() } else { format!("{name}_size") };
        for row in &mut sizes.rows {
            if let Some(bytes) = row[index].as_deref().and_then(|value| value.parse().ok()) {
                row[index] = Some(readable_size(bytes));
            }
        }
    }
    sizes
}

pub(in crate::view) fn readable_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024. && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{size:.1} {}", UNITS[unit]) }
}

pub struct SettingsView {
    all: QueryResult,
    search: Entity<InputState>,
    grid: Entity<TableState<Grid>>,
    loading: Loading,
    _search: Subscription,
}

impl SettingsView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let grid = cx.new(|cx| new_grid_state(window, cx));
        let (search, changes) =
            text_field("", tr!("Find a setting"), window, cx, |view: &mut Self, cx| view.filter(cx));
        let read = runtime::spawn(cx, async move { maintenance::settings(&server).await });
        let loading = cx.spawn(async move |view, cx| {
            let read = read.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.loading = match read {
                    Ok(settings) => {
                        view.all = settings;
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                view.filter(cx);
            });
        });
        Self {
            all: QueryResult::default(),
            search,
            grid,
            loading: Loading::Reading(loading),
            _search: changes,
        }
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let wanted = text_of(&self.search, cx).to_lowercase();
        let is_wanted = |row: &&Row| row.iter().flatten().any(|value| value.to_lowercase().contains(&wanted));
        let shown = QueryResult {
            columns: self.all.columns.clone(),
            rows: self.all.rows.iter().filter(is_wanted).cloned().collect(),
            is_cut: false,
        };
        replace_grid(&self.grid, Grid::of_result(shown, cx), cx);
        cx.notify();
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search = Input::new(&self.search).id("find-setting").aria_label(tr!("Find a setting")).small();
        let content = self
            .loading
            .render(cx)
            .unwrap_or_else(|| div().size_full().child(data_table(&self.grid, cx)).into_any_element());
        v_flex()
            .size_full()
            .child(bar(cx).child(search.cleanable(true)))
            .child(div().flex_1().min_h_0().child(content))
    }
}

pub struct ExtensionsView {
    server: Arc<Server>,
    extensions: Vec<Extension>,
    search: Entity<InputState>,
    loading: Loading,
    _search: Subscription,
}

impl ExtensionsView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (search, changes) =
            text_field("", tr!("Find an extension"), window, cx, |_: &mut Self, cx| cx.notify());
        let mut view =
            Self { server, extensions: Vec::new(), search, loading: Loading::Done, _search: changes };
        view.read(cx);
        view
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let read = runtime::spawn(cx, async move { maintenance::extensions(&server).await });
        self.loading = Loading::Reading(cx.spawn(async move |view, cx| {
            let read: Result<Vec<Extension>> = read.await;
            _ = view.update(cx, |view, cx| {
                view.loading = match read {
                    Ok(extensions) => {
                        view.extensions = extensions;
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_extension(&self, index: usize, extension: &Extension, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let version = extension.installed.clone().unwrap_or_default();
        let is_old = extension.installed.as_ref().is_some_and(|installed| *installed != extension.available);
        let mut actions = Vec::new();
        if is_old {
            actions.push((tr!("Update"), maintenance::update_extension as fn(&str) -> _));
        }
        actions.push(match extension.installed {
            Some(_) => (tr!("Remove"), maintenance::drop_extension as fn(&str) -> _),
            None => (tr!("Install"), maintenance::install_extension as fn(&str) -> _),
        });
        let buttons = actions.into_iter().map(|(label, steps)| {
            let name = extension.name.clone();
            Button::new((SharedString::from(label.clone()), index)).ghost().small().label(label).on_click(
                cx.listener(move |view, _, window, cx| {
                    let this = cx.weak_entity();
                    let steps = steps(&name);
                    propose(&view.server, steps, Some(name.clone()), window, cx, move |_, _, cx| {
                        _ = this.update(cx, |view, cx| view.read(cx));
                    });
                }),
            )
        });
        h_flex()
            .flex_shrink_0()
            .h_10()
            .pl_3()
            .pr_2()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .text_sm()
            .child(
                div()
                    .w(px(200.))
                    .flex_shrink_0()
                    .truncate()
                    .child(Label::new(extension.name.clone()).id(("extension-name", index))),
            )
            .child(div().w(px(56.)).flex_shrink_0().text_color(theme.muted_foreground).child(version))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(extension.purpose.clone()),
            )
            .children(buttons)
    }
}

impl Render for ExtensionsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search =
            Input::new(&self.search).id("find-extension").aria_label(tr!("Find an extension")).small();
        let wanted = text_of(&self.search, cx).to_lowercase();
        let content = self.loading.render(cx).unwrap_or_else(|| {
            let found = self.extensions.iter().enumerate().filter(|(_, extension)| {
                extension.name.to_lowercase().contains(&wanted)
                    || extension.purpose.to_lowercase().contains(&wanted)
            });
            let rows: Vec<_> =
                found.map(|(index, extension)| self.render_extension(index, extension, cx)).collect();
            v_flex().id("extensions").size_full().overflow_y_scroll().children(rows).into_any_element()
        });
        v_flex()
            .size_full()
            .child(bar(cx).child(search.cleanable(true)))
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::readable_size;

    #[test]
    fn sizes_are_short() {
        assert_eq!(readable_size(512), "512 B");
        assert_eq!(readable_size(8192), "8.0 kB");
        assert_eq!(readable_size(5 * 1024 * 1024 * 1024), "5.0 GB");
    }
}
