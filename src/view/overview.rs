//! The first page of a connection: what is in the database, what is large, and what is worth a look.
//!
//! Each part loads by itself and is left out when the server cannot tell.

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    *,
};

use super::{
    format::{format_bytes, group_thousands},
    health::HealthView,
};
use crate::{
    assets::ASK,
    db::{
        Engine, Server,
        details::{self, ConnectionUse, Facts, TableSize},
        words::Words,
    },
    health::{self, CheckResult},
    runtime, theme,
};

/// The others are on the page of Health.
const SHOWN_PROBLEMS: usize = 5;

/// What the person chose on this page.
pub enum Chosen {
    Health,
    Table {
        schema: String,
        name: String,
    },
    /// A question or a query from the field at the top.
    Text(String),
    /// One that ran before.
    Query(String),
}

/// What is known without asking the server.
#[derive(Clone, Default)]
pub struct Known {
    pub title: SharedString,
    /// Such as "PostgreSQL".
    pub product: SharedString,
    pub table_count: usize,
    pub view_count: usize,
    /// By their estimated rows, for an engine that does not tell sizes.
    pub largest_tables: Vec<TableSize>,
}

pub struct Overview {
    engine: Engine,
    known: Known,
    /// Its findings are shown here too, so it looks only once.
    health: Entity<HealthView>,
    has_checks: bool,
    /// Takes a question or a query. None where the engine speaks no SQL.
    asked: Option<Entity<InputState>>,
    facts: Facts,
    largest_tables: Vec<TableSize>,
    connection_use: Option<ConnectionUse>,
    recent_queries: Vec<SharedString>,
    _loading: [Task<()>; 4],
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Chosen> for Overview {}

impl Overview {
    pub fn new(
        server: &Arc<Server>,
        mut known: Known,
        health: Entity<HealthView>,
        recent: impl FnOnce() -> Vec<SharedString> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.observe(&health, |_, _, cx| cx.notify())];
        let asked = server.engine().speaks_sql().then(|| {
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Ask a question, or write SQL")))
        });
        if let Some(asked) = &asked {
            subscriptions.push(cx.subscribe_in(asked, window, |_, asked, event, window, cx| {
                let text = asked.read(cx).value().trim().to_owned();
                if matches!(event, InputEvent::PressEnter { .. }) && !text.is_empty() {
                    asked.update(cx, |asked, cx| asked.set_value("", window, cx));
                    cx.emit(Chosen::Text(text));
                }
            }));
        }
        let read = runtime::spawn_blocking(cx, move || Ok(recent()));
        let recent = cx.spawn(async move |page, cx| {
            let queries = read.await.unwrap_or_default();
            _ = page.update(cx, |page: &mut Self, cx| {
                page.recent_queries = queries;
                cx.notify();
            });
        });
        let loading = [
            recent,
            load(
                server,
                cx,
                |server| async move { details::read_facts(&server).await },
                |page, facts| {
                    page.facts = facts;
                },
            ),
            load(
                server,
                cx,
                |server| async move { details::largest_tables(&server).await },
                |page, tables| {
                    if !tables.is_empty() {
                        page.largest_tables = tables;
                    }
                },
            ),
            load(
                server,
                cx,
                |server| async move { details::connection_use(&server).await },
                |page, used| {
                    page.connection_use = used;
                },
            ),
        ];
        Self {
            engine: server.engine(),
            largest_tables: std::mem::take(&mut known.largest_tables),
            known,
            has_checks: !health::checks(server.engine()).is_empty(),
            asked,
            _subscriptions: subscriptions,
            health,
            facts: Facts::default(),
            connection_use: None,
            recent_queries: Vec::new(),
            _loading: loading,
        }
    }

    /// After the tables were listed again.
    pub fn set_known(&mut self, known: Known, cx: &mut Context<Self>) {
        self.known = known;
        cx.notify();
    }

    fn render_heading(&self, cx: &App) -> Div {
        let counted = |count: u64, words: Words| {
            (count > 0).then(|| format!("{} {}", group_thousands(count), words.for_count(count)))
        };
        // All keys stand in one list, and its name says nothing.
        let holdings = if self.engine == Engine::Redis {
            let keys = self.largest_tables.first().and_then(|keys| keys.rows);
            counted(keys.unwrap_or_default(), self.engine.rows_are_called())
        } else {
            counted(self.known.table_count as u64, self.engine.tables_are_called())
        };
        let product = match (&self.facts.product, &self.facts.version) {
            (Some(product), _) => product.clone(),
            (None, Some(version)) => format!("{} {version}", self.known.product),
            (None, None) => self.known.product.to_string(),
        };
        let facts: Vec<String> = [
            self.facts.bytes.map(format_bytes),
            holdings,
            counted(self.known.view_count as u64, Words { one: phrase!("view"), many: phrase!("views") }),
            Some(product),
        ]
        .into_iter()
        .flatten()
        .collect();
        v_flex()
            .child(
                div().text_size(px(20.)).line_height(px(28.)).font_medium().child(self.known.title.clone()),
            )
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(facts.join(", ")))
    }

    /// What is typed here opens as a query. It never runs by itself.
    fn render_asked(&self, cx: &App) -> Option<Div> {
        let muted = cx.theme().muted_foreground;
        let field = Input::new(self.asked.as_ref()?)
            .id("ask-or-query")
            .aria_label(tr!("Ask a question, or write SQL"))
            .h(px(48.))
            .prefix(Icon::empty().path(ASK).size_4().text_color(muted))
            .suffix(div().text_xs().text_color(theme::faint()).child(tr!("Return")));
        Some(div().w_full().child(field))
    }

    /// The bar shows how a table compares to the largest one, by size or else by rows.
    fn render_largest_tables(&self, cx: &mut Context<Self>) -> Option<Div> {
        // There is only one list of keys to compare.
        if self.engine == Engine::Redis {
            return None;
        }
        let words = self.engine.rows_are_called();
        let measure = |table: &TableSize| table.bytes.or(table.rows).unwrap_or_default();
        let largest = self.largest_tables.first().map(measure)?.max(1);
        let muted = cx.theme().muted_foreground;
        let number = |text: Option<String>, width: f32| {
            let number = div().flex_shrink_0().w(px(width)).text_right().text_xs().text_color(muted);
            number.children(text)
        };
        let rows: Vec<_> = self
            .largest_tables
            .iter()
            .enumerate()
            .map(|(index, table)| {
                let share = measure(table) as f32 / largest as f32;
                let bar = div().h_1().bg(theme::share()).w(relative(share.clamp(0.01, 1.)));
                let content = h_flex()
                    .w_full()
                    .gap_3()
                    .child(div().w(px(130.)).flex_shrink_0().truncate().text_sm().child(table.name.clone()))
                    .child(div().flex_1().min_w_0().child(bar))
                    .child(number(
                        table.rows.map(|rows| format!("{} {}", group_thousands(rows), words.for_count(rows))),
                        120.,
                    ))
                    .child(number(table.bytes.map(format_bytes), 56.));
                let chosen = (table.schema.clone(), table.name.clone());
                let open = Button::new(("largest-table", index))
                    .ghost()
                    .w_full()
                    .h_9()
                    .px_0()
                    .accessibility_label(tr!("Open %{table}", table = table.name))
                    .child(content)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let (schema, name) = chosen.clone();
                        cx.emit(Chosen::Table { schema, name });
                    }));
                hairline(cx).child(open)
            })
            .collect();
        let title = match self.engine.tables_are_called().one {
            "collection" => tr!("Largest collections"),
            "index" => tr!("Largest indexes"),
            _ => tr!("Largest tables"),
        };
        Some(section(title).children(rows))
    }

    fn render_problems(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.has_checks {
            return None;
        }
        let health = self.health.clone();
        let health = health.read(cx);
        let muted = cx.theme().muted_foreground;
        let note = |text: String| {
            section(tr!("Worth a look")).child(hairline(cx).py_2().text_sm().text_color(muted).child(text))
        };
        let Some(results) = health.results() else {
            return Some(note(tr!("Looking for problems")));
        };
        let mut problems = health::problems(results);
        if problems.is_empty() {
            return Some(note(tr!("No problems found")));
        }
        let left_out = problems.len().saturating_sub(SHOWN_PROBLEMS);
        problems.truncate(SHOWN_PROBLEMS);
        let rows: Vec<_> = problems
            .into_iter()
            .enumerate()
            .map(|(index, problem)| {
                let icon = Icon::new(IconName::HeartPulse).size_4().text_color(theme::number());
                let text = v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr!(problem.check.title)))
                    .child(div().text_xs().text_color(muted).truncate().child(places_of(problem)));
                let show = Button::new(("show-problem", index))
                    .text()
                    .text_color(cx.theme().link)
                    .xsmall()
                    .label(tr!("Show"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Chosen::Health)));
                hairline(cx).child(
                    h_flex()
                        .items_start()
                        .gap(px(10.))
                        .py(px(10.))
                        .child(div().flex_shrink_0().pt(px(2.)).child(icon))
                        .child(text)
                        .child(show),
                )
            })
            .collect();
        let more = (left_out > 0).then(|| {
            hairline(cx).py_2().text_xs().text_color(muted).child(tr!("%{left_out} more in Health", left_out))
        });
        Some(section(tr!("Worth a look")).children(rows).children(more))
    }

    fn render_recent_queries(&self, cx: &mut Context<Self>) -> Option<Div> {
        let rows: Vec<_> = self
            .recent_queries
            .iter()
            .enumerate()
            .map(|(index, query)| {
                // One line is enough to know it by.
                let line = query.split_whitespace().collect::<Vec<_>>().join(" ");
                let text = div().w_full().min_w_0().truncate().text_left().text_xs();
                let text = text.font_family(cx.theme().mono_font_family.clone()).child(line);
                let query = query.to_string();
                let open = Button::new(("recent-query", index))
                    .ghost()
                    .w_full()
                    .h_9()
                    .px_0()
                    .accessibility_label(tr!("Open this query"))
                    .child(text)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(Chosen::Query(query.clone()))));
                hairline(cx).child(open)
            })
            .collect();
        (!rows.is_empty()).then(|| section(tr!("Recent queries")).children(rows))
    }

    fn render_connections(&self, cx: &App) -> Option<Div> {
        let ConnectionUse { used, allowed } = self.connection_use.filter(|used| used.allowed > 0)?;
        let share = (used as f32 / allowed as f32).clamp(0., 1.);
        let bar = div()
            .flex_1()
            .h_1()
            .bg(cx.theme().secondary_active)
            .child(div().h_full().bg(cx.theme().link).w(relative(share)));
        let label =
            tr!("%{used} of %{allowed}", used = group_thousands(used), allowed = group_thousands(allowed));
        let label = div().flex_shrink_0().text_xs().text_color(cx.theme().muted_foreground).child(label);
        Some(
            section(tr!("Connections"))
                .child(hairline(cx).child(h_flex().h_9().gap_6().child(bar).child(label))),
        )
    }
}

/// Such as "public.orders, orders_customer_id_fkey, on customer_id" or "public.orders and 3 more".
fn places_of(problem: &CheckResult) -> String {
    let findings = problem.findings.as_ref().map(|findings| findings.list.as_slice()).unwrap_or_default();
    match findings {
        [] => String::new(),
        [only] => format!("{}, {}", health::shown(&only.place), health::shown(&only.detail)),
        [first, others @ ..] => {
            tr!("%{place} and %{count} more", place = health::shown(&first.place), count = others.len())
        }
    }
}

/// Shows a part once it is there. One that fails, for example for lack of rights, stays away.
fn load<T: Send + 'static, Answer: Future<Output = anyhow::Result<T>> + Send + 'static>(
    server: &Arc<Server>,
    cx: &mut Context<Overview>,
    ask: fn(Arc<Server>) -> Answer,
    show: fn(&mut Overview, T),
) -> Task<()> {
    let answer = runtime::spawn(cx, ask(server.clone()));
    cx.spawn(async move |page, cx| {
        if let Ok(part) = answer.await {
            _ = page.update(cx, |page, cx| {
                show(page, part);
                cx.notify();
            });
        }
    })
}

fn section(title: String) -> Div {
    v_flex().w_full().child(div().pb_2().text_sm().font_medium().child(title))
}

fn hairline(cx: &App) -> Div {
    div().w_full().border_t_1().border_color(cx.theme().table_row_border)
}

impl Render for Overview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let left = self.render_largest_tables(cx);
        let right = [self.render_problems(cx), self.render_connections(cx), self.render_recent_queries(cx)];
        let right: Vec<Div> = right.into_iter().flatten().collect();
        // The second column moves under the first one when the window is narrow.
        let mut columns = h_flex().items_start().flex_wrap().gap_x(px(48.)).gap_y(px(36.));
        if let Some(left) = left {
            columns = columns.child(div().flex_grow(1.35).flex_basis(px(340.)).min_w_0().child(left));
        }
        if !right.is_empty() {
            let right = v_flex().gap(px(36.)).children(right);
            columns = columns.child(div().flex_grow(1.).flex_basis(px(260.)).min_w_0().child(right));
        }
        let page = v_flex().w_full().max_w(px(960.)).px(px(48.)).py(px(40.)).gap(px(36.));
        let page = page.child(self.render_heading(cx)).children(self.render_asked(cx)).child(columns);
        div()
            .id("overview")
            .test_support()
            .size_full()
            .child(div().size_full().overflow_y_scrollbar().child(page))
    }
}
