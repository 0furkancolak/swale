//! The connections of the open database's server, and the pool in front of it. Nothing is asked while the view is
//! closed or its window cannot be seen.

use std::{
    hash::{DefaultHasher, Hash as _, Hasher as _},
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    base::SelectionKey,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, Size, StyledExt as _, WindowExt as _,
        button::Button,
        h_flex,
        label::Label,
        notification::Notification,
        table::{Column, DataTable, TableDelegate, TableState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    approval,
    browser::ConnectionLost,
    parts::{bar, error_text, message, retry_button},
};
use crate::{
    activity::{Activity, Ending, Figure, Monitor, Pool, PoolerActivity, Session},
    db::Server,
    guard::{Approval, Author, Change, Undo},
    runtime, theme,
    undo::{Loss, Outlook},
};

const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
/// More pools than this scroll, so the sessions keep their room.
const MAX_VISIBLE_POOLS: usize = 6;

const SESSION_COLUMNS: &[ListColumn] = &[
    ListColumn::text(phrase!("Session"), 90.),
    ListColumn::text(phrase!("User"), 120.),
    ListColumn::text(phrase!("Database"), 120.),
    ListColumn::text(phrase!("Application"), 140.),
    ListColumn::text(phrase!("Client"), 140.),
    ListColumn::text(phrase!("State"), 150.),
    ListColumn::number(phrase!("For"), 90.),
    ListColumn::text(phrase!("Query"), 520.),
];
const STATE_COLUMN: usize = 5;

const POOL_COLUMNS: &[ListColumn] = &[
    ListColumn::text(phrase!("Database"), 140.),
    ListColumn::text(phrase!("User"), 140.),
    ListColumn::text(phrase!("Mode"), 110.),
    ListColumn::number(phrase!("Clients active"), 120.),
    ListColumn::number(phrase!("Clients waiting"), 120.),
    ListColumn::number(phrase!("Longest wait"), 110.),
    ListColumn::number(phrase!("Servers in use"), 120.),
    ListColumn::number(phrase!("Servers idle"), 110.),
    ListColumn::number(phrase!("Pool size"), 90.),
];
const WAITING_CLIENTS_COLUMN: usize = 4;

pub struct ActivityView {
    server: Arc<Server>,
    /// Made by the first reading.
    monitor: Option<Arc<Monitor>>,
    activity: Option<Activity>,
    error: Option<String>,
    /// Waits, then reads. Dropped with the view.
    refreshing: Option<Task<()>>,
    sessions: Entity<TableState<List>>,
    pools: Entity<TableState<List>>,
    _selection: Subscription,
}

impl EventEmitter<ConnectionLost> for ActivityView {}

impl ActivityView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sessions = cx.new(|cx| new_list(SESSION_COLUMNS, phrase!("No other sessions"), window, cx));
        let pools = cx.new(|cx| new_list(POOL_COLUMNS, phrase!("No client has used a pool yet"), window, cx));
        let selection = cx.observe(&sessions, |_, _, cx| cx.notify());
        Self {
            server,
            monitor: None,
            activity: None,
            error: None,
            refreshing: None,
            sessions,
            pools,
            _selection: selection,
        }
    }

    /// How many sessions are listed, or None before the first answer. For tests.
    pub fn listed_sessions(&self) -> Option<usize> {
        self.activity.as_ref().map(|activity| activity.sessions.as_ref().map_or(0, Vec::len))
    }

    fn refresh_after(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let monitor = self.monitor.clone();
        self.refreshing = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let reading = cx.update(|cx| {
                runtime::spawn(cx, async move {
                    let monitor = match monitor {
                        Some(monitor) => monitor,
                        None => Arc::new(Monitor::start(server).await),
                    };
                    let activity = monitor.read().await?;
                    Ok((monitor, activity))
                })
            });
            let answer = reading.await;
            _ = view.update(cx, |view: &mut Self, cx| view.finish_refresh(answer, cx));
        }));
    }

    fn finish_refresh(&mut self, answer: anyhow::Result<(Arc<Monitor>, Activity)>, cx: &mut Context<Self>) {
        self.refreshing = None;
        match answer {
            Ok((monitor, activity)) => {
                let sessions = activity.sessions.iter().flatten().map(session_row).collect();
                replace_rows(&self.sessions, sessions, cx);
                let pools = activity.pooler.iter().flat_map(|pooler| &pooler.pools).map(pool_row).collect();
                replace_rows(&self.pools, pools, cx);
                self.monitor = Some(monitor);
                self.activity = Some(activity);
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    fn try_again(&mut self, cx: &mut Context<Self>) {
        if self.server.is_closed() {
            cx.emit(ConnectionLost);
            return;
        }
        self.error = None;
        // The pooler may be what broke, so look for it again.
        self.monitor = None;
        cx.notify();
    }

    fn selected_session(&self, cx: &App) -> Option<&Session> {
        let index = self.sessions.read(cx).selected_row()?;
        self.activity.as_ref()?.sessions.as_ref()?.get(index)
    }

    fn ask_to_end(
        &mut self,
        ending: Ending,
        session: Session,
        statement: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let change = Change {
            statements: vec![statement],
            rows: None,
            table: None,
            undo: Undo::Stays,
            author: Author::Person,
            outlook: Outlook::CannotBeUndone(Loss {
                reason: match ending {
                    Ending::Query => tr!("The program that sent the query gets an error."),
                    Ending::Session => {
                        tr!("The server disconnects the program and rolls back what it has open.")
                    }
                },
                lost: vec![describe_session(ending, &session)],
                needs_room: false,
            }),
            more: None,
        };
        let view = cx.entity().downgrade();
        approval::ask(change, &self.server, window, cx, move |approval, window, cx| {
            _ = view.update(cx, |view, cx| view.end(ending, session, approval, window, cx));
        });
    }

    fn end(
        &mut self,
        ending: Ending,
        session: Session,
        approval: Approval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(monitor) = self.monitor.clone() else { return };
        let ended = runtime::spawn(cx, async move { monitor.end(ending, &session, approval).await });
        cx.spawn_in(window, async move |view, cx| {
            let ended = ended.await;
            _ = view.update_in(cx, |view, window, cx| match ended {
                Ok(()) => view.refresh_after(Duration::ZERO, cx),
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
    }

    // Rendering

    fn render_activity(&self, activity: &Activity, cx: &mut Context<Self>) -> Div {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let notes = activity.notes.iter().map(|note| {
            div()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child(note.clone())
        });
        let has_sessions = activity.sessions.is_some();
        let pooler = activity.pooler.as_ref().map(|pooler| self.render_pooler(pooler, has_sessions, cx));
        let figures = (!activity.figures.is_empty()).then(|| render_figures(&activity.figures, cx));
        let sessions = has_sessions.then(|| {
            div()
                .flex_1()
                .min_h_0()
                .bg(theme::well())
                .child(DataTable::new(&self.sessions).bordered(false).small())
        });
        let selected = self.selected_session(cx).map(|session| self.render_session(session, cx));
        v_flex()
            .flex_1()
            .min_h_0()
            .children(pooler)
            .children(figures)
            .children(notes)
            .children(sessions)
            .children(selected)
    }

    fn render_pooler(&self, pooler: &PoolerActivity, shares_room: bool, cx: &App) -> Div {
        let table = div().bg(theme::well()).child(DataTable::new(&self.pools).bordered(false).small());
        let visible_rows = pooler.pools.len().clamp(1, MAX_VISIBLE_POOLS);
        let height = Size::Small.table_row_height() * (visible_rows + 1) as f32;
        v_flex()
            .map(|this| if shares_room { this.flex_shrink_0() } else { this.flex_1().min_h_0() })
            .child(render_figures(&pooler.figures, cx))
            .child(if shares_room {
                table.h(height).border_b_1().border_color(cx.theme().border)
            } else {
                table.flex_1().min_h_0()
            })
    }

    /// The selected session with room to read its query.
    fn render_session(&self, session: &Session, cx: &mut Context<Self>) -> Div {
        let endings = [
            ("cancel-query", tr!("Cancel query"), Ending::Query),
            ("end-session", tr!("End session"), Ending::Session),
        ];
        let actions = endings.into_iter().filter_map(|(id, label, ending)| {
            let statement = self.monitor.as_ref()?.statement(ending, session)?;
            let session = session.clone();
            let has_nothing_to_stop = ending == Ending::Query && session.is_idle();
            let button = Button::new(id).outline().small().label(label).disabled(has_nothing_to_stop);
            Some(button.on_click(cx.listener(move |view, _, window, cx| {
                view.ask_to_end(ending, session.clone(), statement.clone(), window, cx);
            })))
        });
        let actions = h_flex().flex_shrink_0().gap_2().children(actions);
        let query = Label::new(session.query.clone())
            .id("session-query-text")
            .selectable(true)
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone());
        h_flex()
            .flex_shrink_0()
            .items_start()
            .pl_3()
            .pr_2()
            .py_2()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("session-query")
                    .flex_1()
                    .min_w_0()
                    .max_h(px(120.))
                    .overflow_y_scroll()
                    .py_1()
                    .child(query),
            )
            .child(actions)
    }
}

impl Render for ActivityView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A window that is covered or minimized draws nothing, so its next reading waits until it is seen again.
        if self.refreshing.is_none() && self.error.is_none() {
            let delay = if self.activity.is_some() { REFRESH_INTERVAL } else { Duration::ZERO };
            self.refresh_after(delay, cx);
        }
        let header = bar(cx).child(div().font_medium().child(tr!("Activity")));
        let failure = self.error.clone().map(|error| {
            h_flex()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(div().flex_1().min_w_0().child(error_text("activity-error", error, cx)))
                .child(retry_button(cx.listener(|view, _: &ClickEvent, _, cx| view.try_again(cx))))
        });
        let content = match &self.activity {
            Some(activity) => self.render_activity(activity, cx),
            None if self.error.is_some() => div().flex_1(),
            None => message(tr!("Asking the server"), "", cx),
        };
        v_flex().size_full().child(header).child(content).children(failure)
    }
}

/// Without its query, whose values may be nobody's business and which is in view behind the dialog.
fn describe_session(ending: Ending, session: &Session) -> String {
    let what = match ending {
        Ending::Query => tr!("The running query of session %{id}", id = session.id),
        Ending::Session => tr!("Session %{session}", session = session.id),
    };
    let details = [
        (tr!("user"), &session.user),
        (tr!("database"), &session.database),
        (tr!("application"), &session.application),
        (tr!("client"), &session.client),
    ];
    let mut text = what;
    for (label, value) in details.iter().filter(|(_, value)| !value.is_empty()) {
        text.push_str(&format!(", {label} {value}"));
    }
    text
}

fn render_figures(figures: &[Figure], cx: &App) -> Div {
    let theme = cx.theme();
    let figures = figures.iter().map(|figure| {
        h_flex().gap_1p5().child(div().text_color(theme.muted_foreground).child(figure.label.clone())).child(
            div()
                .font_medium()
                .when(figure.is_alarming, |this| this.text_color(theme.danger))
                .child(figure.value.clone()),
        )
    });
    h_flex()
        .flex_shrink_0()
        .flex_wrap()
        .min_h_10()
        .px_3()
        .py_2()
        .gap_x_5()
        .gap_y_1()
        .border_b_1()
        .border_color(theme.border)
        .text_sm()
        .children(figures)
}

/// Such as "waiting for 4711, 4712".
fn describe_state(session: &Session) -> String {
    if session.blocked_by.is_empty() {
        session.state.clone()
    } else {
        tr!("waiting for %{blocked_by}", blocked_by = session.blocked_by.join(", "))
    }
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (minutes, hours, days) = (seconds / 60, seconds / 3_600, seconds / 86_400);
    match seconds {
        0 if duration.is_zero() => "0 s".into(),
        0 => format!("{} ms", duration.as_millis()),
        1..60 => format!("{seconds} s"),
        60..3_600 => format!("{minutes} m {} s", seconds % 60),
        3_600..86_400 => format!("{hours} h {} m", minutes % 60),
        _ => format!("{days} d {} h", hours % 24),
    }
}

// The two tables

struct ListColumn {
    name: &'static str,
    width: f32,
    is_numeric: bool,
}

impl ListColumn {
    const fn text(name: &'static str, width: f32) -> Self {
        Self { name, width, is_numeric: false }
    }

    const fn number(name: &'static str, width: f32) -> Self {
        Self { name, width, is_numeric: true }
    }
}

struct ListRow {
    /// Finds the selected row again when others come and go.
    key: u64,
    cells: Vec<SharedString>,
    alarming_column: Option<usize>,
}

struct List {
    columns: &'static [ListColumn],
    /// Kept over a refresh, because a person can change them.
    widths: Vec<Pixels>,
    rows: Vec<ListRow>,
    empty_text: &'static str,
}

fn new_list(
    columns: &'static [ListColumn],
    empty_text: &'static str,
    window: &mut Window,
    cx: &mut Context<TableState<List>>,
) -> TableState<List> {
    let widths = columns.iter().map(|column| px(column.width)).collect();
    let mut state = TableState::new(List { columns, widths, rows: Vec::new(), empty_text }, window, cx)
        .col_selectable(false)
        .col_movable(false);
    state.row_header = false;
    state
}

fn replace_rows(list: &Entity<TableState<List>>, rows: Vec<ListRow>, cx: &mut App) {
    list.update(cx, |table, cx| {
        for column in 0..table.delegate().columns.len() {
            if let Some(width) = table.col_width(column) {
                table.delegate_mut().widths[column] = width;
            }
        }
        table.delegate_mut().rows = rows;
        table.refresh(cx);
    });
}

fn session_row(session: &Session) -> ListRow {
    let query = session.query.split_whitespace().collect::<Vec<_>>().join(" ");
    let cells = [
        session.id.clone(),
        session.user.clone(),
        session.database.clone(),
        session.application.clone(),
        session.client.clone(),
        describe_state(session),
        session.duration.map(format_duration).unwrap_or_default(),
        query,
    ];
    ListRow {
        key: hash(&[&session.id]),
        cells: cells.map(SharedString::from).into(),
        alarming_column: session.is_waiting.then_some(STATE_COLUMN),
    }
}

fn pool_row(pool: &Pool) -> ListRow {
    let cells = [
        pool.database.clone(),
        pool.user.clone(),
        pool.mode.clone(),
        pool.active_clients.to_string(),
        pool.waiting_clients.to_string(),
        format_duration(pool.longest_wait),
        pool.active_servers.to_string(),
        pool.idle_servers.to_string(),
        pool.max_servers.map(|count| count.to_string()).unwrap_or_default(),
    ];
    ListRow {
        key: hash(&[&pool.database, &pool.user]),
        cells: cells.map(SharedString::from).into(),
        alarming_column: (pool.waiting_clients > 0).then_some(WAITING_CLIENTS_COLUMN),
    }
}

fn hash(parts: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

impl TableDelegate for List {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let info = &self.columns[index];
        let side = px(12.);
        let column = Column::new(info.name, tr!(info.name))
            .movable(false)
            .width(self.widths[index])
            .paddings(Edges { left: side, right: side, ..Edges::default() });
        if info.is_numeric { column.text_right() } else { column }
    }

    fn row_key(&self, row: usize, _: &App) -> Option<SelectionKey> {
        self.rows.get(row).map(|row| row.key.into())
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = &self.rows[row];
        let is_alarming = row.alarming_column == Some(column);
        let text = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .when(self.columns[column].is_numeric, |this| this.text_right().text_color(theme::number()))
            .when(is_alarming, |this| this.text_color(cx.theme().danger))
            .child(row.cells[column].clone());
        h_flex().size_full().text_xs().font_family(cx.theme().mono_font_family.clone()).child(text)
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        Some(self.rows[row].cells[column].clone())
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        h_flex().size_full().justify_center().text_sm().text_color(muted).child(tr!(self.empty_text))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::format_duration;

    #[test]
    fn a_duration_shows_its_two_largest_units() {
        let shown = [0, 59, 192, 7_500, 273_600].map(|seconds| format_duration(Duration::from_secs(seconds)));
        assert_eq!(shown, ["0 s", "59 s", "3 m 12 s", "2 h 5 m", "3 d 4 h"]);
        assert_eq!(format_duration(Duration::from_millis(250)), "250 ms");
    }
}
