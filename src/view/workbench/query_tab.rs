//! One query tab: the editor, what runs, and what came back.

use std::{collections::VecDeque, ops::Range, rc::Rc, sync::Arc, time::Instant};

use anyhow::anyhow;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Enter, IndentInline, Input, InputEvent, InputState, TabSize},
        label::Label,
        menu::DropdownMenu as _,
        notification::Notification,
        resizable::{resizable_panel, v_resizable},
        tab::{Tab as TabHead, TabBar},
        v_flex,
    },
    *,
};

use super::{
    Place,
    answer::{Answer, Shown},
    chart::ChartView,
    dialog_button,
    margin::{self, RunMargin},
    origin::Origin,
    parameters::{Filled, Parameters},
    pick::{Pick, PickList},
    review::review,
};
use crate::{
    assistant::Question,
    db::{Engine, QueryResult, Server, edit::Changed},
    guard::{Approval, Author, NeedsApproval},
    runtime,
    schema::Schema,
    settings::Settings,
    theme,
    view::{
        ask_bar::{AskBar, Requested, Written},
        completion::Completion,
        export_button::{ExportButton, ExportRows},
        format::{format_changed_rows, format_row_count},
        grid::{Grid, new_grid_state, replace_grid},
        menus::key,
        parts::bar,
        sql_colors::color_sql,
    },
    workbench::{
        edit,
        explain::{Measure, explain_statement, read_plan},
        history::{self, Entry, History},
        params::{self, Values},
        saved::{SavedQueries, SavedQuery},
        split::{Placed, place_statements, split, statement_at},
    },
};

/// All answers of one run together hold at most this many rows. The rest stays on the server.
const MAX_ROWS: usize = 10_000;
/// Running many statements still shows a useful part of each.
const MIN_ROWS_EACH: usize = 100;
/// A pasted script has no use for a tab per statement beyond this.
const MAX_STATEMENTS: usize = 200;
const KEY_CONTEXT: &str = "SwaleQuery";

actions!(
    swale,
    [
        RunQuery,
        RunAll,
        StopQuery,
        ExplainQuery,
        ExplainAndRun,
        FormatQuery,
        ToggleComment,
        SaveQuery,
        ShowHistory,
        ShowSaved
    ]
);

pub fn init(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    let keys = [
        key("secondary-enter", RunQuery, context, cx),
        key("secondary-shift-enter", RunAll, context, cx),
        key("secondary-.", StopQuery, context, cx),
        // The kit gives this key to the editor, for something that Swale does not offer.
        key("secondary-.", StopQuery, Some("SwaleQuery > Input"), cx),
        key("secondary-e", ExplainQuery, context, cx),
        key("secondary-alt-l", FormatQuery, context, cx),
        key("secondary-/", ToggleComment, context, cx),
        key("secondary-alt-c", ToggleComment, context, cx),
        key("secondary-s", SaveQuery, context, cx),
        key("secondary-shift-s", ExportRows, context, cx),
        key("secondary-y", ShowHistory, context, cx),
        key("secondary-o", ShowSaved, context, cx),
    ];
    cx.bind_keys(keys);
}

pub enum QueryEvent {
    ConnectionLost,
    /// A statement that may have changed data ran.
    DataChanged,
    /// The text or the name.
    Changed,
    /// Belongs in a tab of its own.
    OpenText {
        text: SharedString,
        saved_as: Option<String>,
    },
}

/// What to do with the answer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Rows,
    Plan,
}

/// How one statement may run.
enum Permission {
    ReadOnly,
    ChangeData(Approval),
}

struct Job {
    /// The place of its answer.
    index: usize,
    /// With the placeholders of the engine.
    statement: String,
    values: Values,
    purpose: Purpose,
}

struct Run {
    waiting: VecDeque<Job>,
    rows_each: usize,
    is_stopping: bool,
    _task: Task<()>,
}

/// A run that stopped at a statement which may change data. It goes on after the review.
struct Paused {
    job: Job,
    waiting: VecDeque<Job>,
    rows_each: usize,
    /// Until the review is open.
    _opening: Task<()>,
}

pub struct QueryTab {
    place: Place,
    number: usize,
    text: Entity<EditorState>,
    schema: Arc<Schema>,
    /// As of the last change of the text.
    statements: Vec<Placed>,
    parameters: Entity<Parameters>,
    ask_bar: Entity<AskBar>,
    /// The name among the saved queries, and the text as it is there.
    saved: Option<(String, SharedString)>,
    answers: Vec<Answer>,
    current_answer: usize,
    run: Option<Run>,
    paused: Option<Paused>,
    origin: Origin,
    _subscriptions: [Subscription; 5],
}

/// The name without its folders.
pub fn title(number: usize, saved_as: Option<&str>) -> SharedString {
    match saved_as {
        Some(name) => name.rsplit('/').next().unwrap_or(name).to_owned().into(),
        None => format!("Query {number}").into(),
    }
}

impl EventEmitter<QueryEvent> for QueryTab {}

impl QueryTab {
    pub fn new(
        place: Place,
        initial_text: SharedString,
        origin: Origin,
        number: usize,
        schema: Arc<Schema>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let engine = place.server.engine();
        let language = if engine.looks_like_sql() { "sql" } else { "text" };
        let text = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language(language)
                .folding(false)
                .indent_guides(false)
                .placeholder(example(engine))
                .default_value(initial_text);
            color_sql(&mut editor, engine, cx);
            editor
        });
        let parameters = cx.new(|_| Parameters::default());
        let ask_bar = cx.new(|cx| AskBar::new(place.server.clone(), window, cx));
        let subscriptions = [
            cx.subscribe_in(&text, window, |tab, _, event, window, cx| match event {
                InputEvent::PressEnter { secondary: true, shift } => {
                    if *shift {
                        tab.run_all(window, cx)
                    } else {
                        tab.run_current(window, cx)
                    }
                }
                InputEvent::Change => tab.on_text_change(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&parameters, window, |tab, _, _: &Filled, window, cx| {
                tab.run_current(window, cx)
            }),
            cx.subscribe(&ask_bar, |tab, _, Requested(request), cx| tab.ask(request.clone(), cx)),
            cx.subscribe_in(&ask_bar, window, |tab, _, Written(query), window, cx| {
                // An edit like any other, so undo brings back what was there.
                tab.text.update(cx, |text, cx| text.replace_all(query.clone(), window, cx));
                tab.origin = Origin::claude_wrote(query.clone(), cx);
                tab.on_text_change(window, cx);
                tab.focus(window, cx);
            }),
            cx.observe_global_in::<Settings>(window, Self::apply_settings),
        ];
        let mut tab = Self {
            place,
            number,
            text,
            schema,
            statements: Vec::new(),
            parameters,
            ask_bar,
            saved: None,
            answers: Vec::new(),
            current_answer: 0,
            run: None,
            paused: None,
            origin,
            _subscriptions: subscriptions,
        };
        tab.apply_settings(window, cx);
        tab.on_text_change(window, cx);
        tab
    }

    fn apply_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Settings { wraps_lines, tab_width, .. } = *cx.global::<Settings>();
        self.offer_suggestions(cx);
        self.text.update(cx, |text, cx| {
            text.set_soft_wrap(wraps_lines, window, cx);
            text.set_tab_size(TabSize { tab_size: tab_width, ..TabSize::default() }, cx);
        });
    }

    pub fn place(&self) -> &Place {
        &self.place
    }

    fn engine(&self) -> Engine {
        self.place.server.engine()
    }

    pub fn is_claudes(&self, cx: &App) -> bool {
        self.origin.is_claude(&self.text(cx))
    }

    pub fn text(&self, cx: &App) -> SharedString {
        self.text.read(cx).value()
    }

    pub fn title(&self, cx: &App) -> SharedString {
        let title = title(self.number, self.saved_as());
        let is_changed = self.saved.as_ref().is_some_and(|(_, saved_text)| self.text(cx) != *saved_text);
        if is_changed { format!("{title} *").into() } else { title }
    }

    pub fn saved_as(&self) -> Option<&str> {
        self.saved.as_ref().map(|(name, _)| name.as_str())
    }

    /// For a tab from the last start. Its file may have changed since.
    pub fn restore_saved_name(&mut self, name: String, cx: &mut Context<Self>) {
        let read = self.saved_queries().read(&name);
        if let Ok(text) = read {
            self.saved = Some((name, text.into()));
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.text.focus_handle(cx).focus(window, cx);
    }

    pub fn focus_assistant(&self, window: &mut Window, cx: &mut App) {
        self.ask_bar.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub fn suggest_from(&mut self, schema: Arc<Schema>, cx: &mut Context<Self>) {
        self.schema = schema;
        self.offer_suggestions(cx);
    }

    fn offer_suggestions(&self, cx: &mut Context<Self>) {
        let completion = Completion { engine: self.engine(), schema: self.schema.clone() };
        let is_on = cx.global::<Settings>().suggests;
        self.text.update(cx, |text, _| {
            text.lsp_mut().completion_provider = if is_on { Some(Rc::new(completion)) } else { None };
        });
    }

    /// Frees the rows nobody pinned, and keeps the text and everything else.
    pub fn put_rows_away(&mut self, cx: &mut Context<Self>) {
        if self.run.is_some() {
            return;
        }
        for answer in self.answers.iter_mut().filter(|answer| !answer.is_pinned) {
            if let Shown::Rows { .. } = answer.shown {
                answer.shown = Shown::PutAway;
            }
        }
        cx.notify();
    }

    fn on_text_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        self.statements = place_statements(&text, self.engine());
        let names = params::parameter_names(&text, self.engine());
        self.parameters.update(cx, |parameters, cx| parameters.set_names(names, window, cx));
        // A review is only for the text that was refused.
        self.paused = None;
        self.origin.on_change(&text);
        cx.emit(QueryEvent::Changed);
        cx.notify();
    }

    /// Tab accepts a suggestion, as Enter does.
    fn on_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        if self.text.read(cx).completion_menu_state().open {
            cx.stop_propagation();
            window.dispatch_action(Box::new(Enter { secondary: false, shift: false }), cx);
        }
    }

    // Claude

    /// Asks about the query in the editor and the error it gave.
    fn ask(&mut self, request: String, cx: &mut Context<Self>) {
        let failed = self.answers.get(self.current_answer).and_then(|answer| match &answer.shown {
            Shown::Failed(error) => Some(error.clone()),
            _ => None,
        });
        let query = self.text(cx).trim().to_owned();
        self.ask_bar.update(cx, |bar, cx| bar.ask(Question { request, query, query_error: failed }, cx));
    }

    /// For a question that is not about the query in the editor.
    pub fn ask_about(&mut self, request: String, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_bar.update(cx, |bar, cx| {
            bar.set_request(&request, window, cx);
            bar.ask(Question { request, query: String::new(), query_error: None }, cx);
        });
    }

    // Running

    /// The selected text, or the statement at the cursor.
    fn chosen_statements(&self, cx: &App) -> Vec<String> {
        let editor = self.text.read(cx);
        let text = editor.value();
        let selected = editor.selected_range();
        let pieces: Vec<&str> = if selected.is_empty() {
            statement_at(&text, editor.cursor(), self.engine())
                .map(|range| &text[range])
                .into_iter()
                .collect()
        } else {
            let selected = &text[selected];
            split(selected, self.engine()).into_iter().map(|range| &selected[range]).collect()
        };
        pieces.into_iter().map(str::to_owned).collect()
    }

    fn run_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start(self.chosen_statements(cx), None, window, cx);
    }

    fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let statements = self.statements.iter().map(|placed| text[placed.range.clone()].to_owned());
        self.start(statements.collect(), None, window, cx);
    }

    /// More than one when they share the line.
    fn run_line(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let on_line = self.statements.iter().filter(|placed| placed.line == line);
        let statements = on_line.map(|placed| text[placed.range.clone()].to_owned()).collect();
        self.start(statements, None, window, cx);
    }

    fn can_explain(&self) -> bool {
        explain_statement("", self.engine(), Measure::Estimate).is_some()
    }

    fn explain(&mut self, measure: Measure, window: &mut Window, cx: &mut Context<Self>) {
        // Without a plan the statement itself would run, which nobody asked for.
        if !self.can_explain() {
            return;
        }
        let statements = self.chosen_statements(cx).into_iter().take(1).collect();
        self.start(statements, Some(measure), window, cx);
    }

    fn start(
        &mut self,
        statements: Vec<String>,
        plan: Option<Measure>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.run.is_some() || statements.is_empty() {
            return;
        }
        if statements.len() > MAX_STATEMENTS {
            let advice = format!("Select at most {MAX_STATEMENTS} statements to run at once.");
            return window.push_notification(Notification::error(advice), cx);
        }
        let engine = self.engine();
        let names: Vec<String> =
            statements.iter().flat_map(|statement| params::parameter_names(statement, engine)).collect();
        let needs_values = self
            .parameters
            .update(cx, |parameters, cx| parameters.focus_first_if_all_empty(&names, window, cx));
        if needs_values {
            return;
        }
        self.answers.retain(|answer| answer.is_pinned);
        let first_index = self.answers.len();
        let jobs = statements.iter().enumerate().map(|(position, statement)| {
            let prepared = params::prepare(statement, engine);
            let values = self.parameters.read(cx).values(&prepared.names, cx);
            let explained = plan.and_then(|measure| explain_statement(&prepared.statement, engine, measure));
            Job {
                index: first_index + position,
                purpose: if explained.is_some() { Purpose::Plan } else { Purpose::Rows },
                statement: explained.unwrap_or(prepared.statement),
                values,
            }
        });
        let waiting: VecDeque<Job> = jobs.collect();
        let rows_each = (MAX_ROWS / waiting.len()).max(MIN_ROWS_EACH);
        self.answers.extend(statements.into_iter().map(Answer::waiting));
        self.paused = None;
        self.run = Some(Run { waiting, rows_each, is_stopping: false, _task: Task::ready(()) });
        self.run_next(window, cx);
    }

    fn run_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else { return };
        let Some(job) = run.waiting.pop_front() else {
            self.run = None;
            return cx.notify();
        };
        self.run_job(job, Permission::ReadOnly, window, cx);
    }

    fn run_job(&mut self, job: Job, permission: Permission, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else { return };
        self.current_answer = job.index;
        self.answers[job.index].shown = Shown::Running;
        let (server, rows) = (self.place.server.clone(), run.rows_each);
        let started = Instant::now();
        let may_change = matches!(permission, Permission::ChangeData(_));
        let sent = runtime::spawn(cx, async move {
            let result = send(&server, &job, permission, rows).await;
            Ok((job, result))
        });
        run._task = cx.spawn_in(window, async move |tab, cx| {
            // Err only when the program is ending.
            let Ok((job, result)) = sent.await else { return };
            _ = tab.update_in(cx, |tab, window, cx| {
                // Also after an error, because the statements before it stay in some databases.
                if may_change {
                    cx.emit(QueryEvent::DataChanged);
                }
                let needs_approval = result.as_ref().is_err_and(|error| error.is::<NeedsApproval>());
                if needs_approval {
                    tab.pause(job, window, cx);
                } else {
                    tab.finish(job.index, job.purpose, result, started, window, cx);
                }
            });
        });
        cx.notify();
    }

    /// Nothing was sent. The review opens, and the statements after this one wait for it.
    fn pause(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.run.take() else { return };
        self.answers[job.index].shown = Shown::NeedsReview;
        self.paused =
            Some(Paused { job, waiting: run.waiting, rows_each: run.rows_each, _opening: Task::ready(()) });
        self.open_review(window, cx);
        cx.notify();
    }

    fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.place.server.clone();
        let Some(paused) = &mut self.paused else { return };
        let statement = paused.job.statement.clone();
        let author = if self.origin.is_claude(&statement) { Author::Assistant } else { Author::Person };
        let tab = cx.entity().downgrade();
        paused._opening = review(statement, author, server, window, cx, move |approval, window, cx| {
            _ = tab.update(cx, |tab, cx| tab.go_on(approval, window, cx));
        });
    }

    /// The approval is for the statement of the paused run. `Server` sends what was approved, and nothing else.
    fn go_on(&mut self, approval: Approval, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Paused { job, waiting, rows_each, .. }) = self.paused.take() else { return };
        self.run = Some(Run { waiting, rows_each, is_stopping: false, _task: Task::ready(()) });
        self.run_job(job, Permission::ChangeData(approval), window, cx);
    }

    /// Goes on with the next statement, unless this one failed.
    fn finish(
        &mut self,
        index: usize,
        purpose: Purpose,
        result: anyhow::Result<Changed>,
        started: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let milliseconds = started.elapsed().as_millis() as u64;
        let is_stopping = self.run.as_ref().is_some_and(|run| run.is_stopping);
        let row_count = result.as_ref().ok().map(|changed| match changed.affected_rows {
            Some(count) => count as usize,
            None => changed.result.rows.len(),
        });
        let mut status = format!("{milliseconds} ms");
        let shown = match result {
            Ok(Changed { result, .. }) if purpose == Purpose::Plan => {
                match read_plan(&plan_text(&result), self.engine()) {
                    Ok(steps) => Shown::Plan(steps),
                    Err(error) => Shown::Failed(format!("{error:#}")),
                }
            }
            Ok(Changed { result, affected_rows }) if result.columns.is_empty() => {
                if let Some(count) = affected_rows {
                    status = format!("{} in {milliseconds} ms", format_changed_rows(count));
                }
                Shown::Done
            }
            Ok(Changed { result, .. }) => {
                let rows = format_row_count(result.rows.len(), result.is_cut, None);
                status = format!("{rows} in {milliseconds} ms");
                let grid = cx.new(|cx| new_grid_state(window, cx));
                replace_grid(&grid, Grid::of_result(result), cx);
                let export = cx.new(|_| ExportButton::new(grid.clone(), "query".into()));
                Shown::Rows { grid, chart: None, export }
            }
            Err(_) if is_stopping => Shown::Stopped,
            Err(error) => Shown::Failed(format!("{error:#}")),
        };
        let error = match &shown {
            Shown::Failed(error) => Some(error.clone()),
            Shown::Stopped => Some("Stopped".to_owned()),
            _ => None,
        };
        let has_failed = error.is_some();
        let answer = &mut self.answers[index];
        (answer.shown, answer.status) = (shown, status);
        let statement = answer.statement.clone();
        self.remember(statement, milliseconds, row_count, error, cx);
        if has_failed || is_stopping {
            self.run = None;
            cx.notify();
        } else {
            self.run_next(window, cx);
        }
        if has_failed && self.place.server.is_closed() {
            cx.emit(QueryEvent::ConnectionLost);
        }
    }

    /// The running statement then ends by itself, with an error.
    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else { return };
        run.is_stopping = true;
        let server = self.place.server.clone();
        let cancelled = runtime::spawn(cx, async move { server.cancel().await });
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = cancelled.await {
                _ = cx.update(|window, cx| {
                    let text = format!("The query could not be stopped: {error:#}");
                    window.push_notification(Notification::error(text), cx);
                });
            }
        })
        .detach();
    }

    // History

    fn history(&self) -> History {
        History::of_connection(&self.place.data_folder, &self.place.connection_id)
    }

    fn remember(
        &self,
        statement: String,
        milliseconds: u64,
        rows: Option<usize>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !cx.global::<Settings>().keeps_history {
            return;
        }
        let database = self.place.database.clone();
        let entry = Entry { time: history::now(), database, statement, milliseconds, rows, error };
        let history = self.history();
        // A history that cannot be written must not get in the way of the answer.
        drop(runtime::spawn_blocking(cx, move || history.add(entry)));
    }

    fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.history().entries();
        let entries = match entries {
            Ok(entries) => entries,
            Err(error) => return window.push_notification(Notification::error(format!("{error:#}")), cx),
        };
        let now = history::now();
        let tab = cx.entity().downgrade();
        let choose = {
            let tab = tab.clone();
            move |entry: &Entry, window: &mut Window, cx: &mut App| {
                _ = tab.update(cx, |tab, cx| tab.open_text(entry.statement.clone().into(), None, window, cx));
            }
        };
        let mut list = PickList::new(
            entries,
            history::matches,
            move |entry| describe_entry(entry, now),
            choose,
            window,
            cx,
        );
        list.placeholder = "Search earlier queries";
        list.nothing = "No queries yet";
        list.footer = Some(Rc::new(move |_, _| {
            let tab = tab.clone();
            let clear = Button::new("clear-history").ghost().small().label("Clear history").on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    _ = tab.update(cx, |tab, cx| tab.confirm_clearing_history(window, cx));
                },
            );
            h_flex().p_1().justify_end().child(clear).into_any_element()
        }));
        list.open(window, cx);
    }

    fn confirm_clearing_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let tab = tab.clone();
            alert
                .title("Clear the history?")
                .description("Every earlier query of this connection is deleted. Saved queries stay.")
                .show_cancel(true)
                .ok_text("Clear")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let cleared = tab.read_with(cx, |tab, _| tab.history().clear());
                    if let Ok(Err(error)) = cleared {
                        window.push_notification(Notification::error(format!("{error:#}")), cx);
                    }
                    true
                })
        });
    }

    /// Here when nothing is written yet, otherwise in a new tab, so no text is lost.
    fn open_text(
        &mut self,
        text: SharedString,
        saved_as: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.text(cx).trim().is_empty() {
            return cx.emit(QueryEvent::OpenText { text, saved_as });
        }
        self.origin = Origin::of_other_text(&text, false, cx);
        self.text.update(cx, |editor, cx| editor.set_value(text, window, cx));
        if let Some(name) = saved_as {
            self.set_saved_name(name, cx);
        }
        self.on_text_change(window, cx);
        self.focus(window, cx);
    }

    // Saved queries

    fn saved_queries(&self) -> SavedQueries {
        SavedQueries::in_data_folder(&self.place.data_folder)
    }

    /// Says that the text is the one saved under this name.
    pub fn set_saved_name(&mut self, name: String, cx: &mut Context<Self>) {
        self.saved = Some((name, self.text(cx)));
        cx.emit(QueryEvent::Changed);
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.saved.clone() {
            Some((name, _)) => {
                if let Err(error) = self.save_as(&name, cx) {
                    window.push_notification(Notification::error(format!("{error:#}")), cx);
                }
            }
            None => self.ask_for_name(window, cx),
        }
    }

    fn save_as(&mut self, name: &str, cx: &mut Context<Self>) -> anyhow::Result<()> {
        self.saved_queries().save(name, &self.text(cx))?;
        self.set_saved_name(name.to_owned(), cx);
        Ok(())
    }

    fn save_as_new(&mut self, name: &str, cx: &mut Context<Self>) -> anyhow::Result<()> {
        if self.saved_queries().exists(name)? {
            anyhow::bail!("There is already a query with this name");
        }
        self.save_as(name, cx)
    }

    fn ask_for_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Folder/Name"));
        let tab = cx.entity().downgrade();
        let error = cx.new(|_| String::new());
        let needs_focus = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if needs_focus.replace(false) {
                name.focus_handle(cx).focus(window, cx);
            }
            let (tab, typed, shown_error) = (tab.clone(), name.clone(), error.clone());
            let error_line = Some(error.read(cx).clone()).filter(|error| !error.is_empty());
            let error_line =
                error_line.map(|error| div().text_sm().text_color(cx.theme().danger).child(error));
            let field = Input::new(&name).id("query-name").aria_label("Name");
            dialog
                .title("Save query")
                .w(px(420.))
                .child(v_flex().gap_2().child(field).children(error_line))
                .footer(dialog_button("save-query", "Save"))
                .on_ok(move |_, _, cx| {
                    let name = typed.read(cx).value().trim().to_owned();
                    let saved = tab.update(cx, |tab, cx| tab.save_as_new(&name, cx));
                    let Ok(Err(problem)) = saved else { return true };
                    shown_error.update(cx, |error, cx| {
                        *error = format!("{problem:#}");
                        cx.notify();
                    });
                    false
                })
        });
    }

    fn show_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.saved_queries();
        let queries = match saved.list() {
            Ok(queries) => queries,
            Err(error) => return window.push_notification(Notification::error(format!("{error:#}")), cx),
        };
        let tab = cx.entity().downgrade();
        let search = |query: &SavedQuery, text: &str| {
            let name = query.name.to_lowercase();
            text.to_lowercase().split_whitespace().all(|word| name.contains(word))
        };
        let folder_of_all = saved.clone();
        let describe = move |query: &SavedQuery| {
            let (folder, name) = query.name.rsplit_once('/').unwrap_or(("", &query.name));
            let (deleted, saved) = (query.name.clone(), folder_of_all.clone());
            let delete = Rc::new(move |_: &mut Window, _: &mut App| {
                let (name, saved) = (deleted.clone(), saved.clone());
                Button::new(SharedString::from(format!("delete-{name}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Trash)
                    .tooltip("Delete")
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.close_dialog(cx);
                        confirm_deleting(name.clone(), saved.clone(), window, cx);
                    })
                    .into_any_element()
            });
            Pick {
                title: name.to_owned().into(),
                detail: folder.to_owned().into(),
                is_failed: false,
                button: Some(delete),
            }
        };
        let choose =
            move |query: &SavedQuery, window: &mut Window, cx: &mut App| match saved.read(&query.name) {
                Ok(text) => {
                    let name = query.name.clone();
                    _ = tab.update(cx, |tab, cx| tab.open_text(text.into(), Some(name), window, cx));
                }
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            };
        let mut list = PickList::new(queries, search, describe, choose, window, cx);
        list.placeholder = "Search saved queries";
        list.nothing = "Nothing saved yet. Press Cmd+S in a query.";
        list.open(window, cx);
    }

    // Changing the text

    fn toggle_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine();
        self.text.update(cx, |editor, cx| {
            let (range, changed) = edit::toggle_comment(&editor.value(), editor.selected_range(), engine);
            replace_range(editor, range, changed, window, cx);
        });
        self.on_text_change(window, cx);
    }

    /// The selection, or everything.
    fn format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine();
        let is_formatted = self.text.update(cx, |editor, cx| {
            let text = editor.value();
            let selected = editor.selected_range();
            let range = if selected.is_empty() { 0..text.len() } else { selected };
            let Some(formatted) = edit::format_sql(&text[range.clone()], engine) else { return false };
            replace_range(editor, range, formatted, window, cx);
            true
        });
        if !is_formatted {
            let text = "This text was left as it is, because formatting would change its meaning.";
            window.push_notification(Notification::warning(text), cx);
        }
        self.on_text_change(window, cx);
    }

    // Rendering

    fn toggle_chart(&mut self, cx: &mut Context<Self>) {
        if let Some(Answer { shown: Shown::Rows { grid, chart, .. }, .. }) =
            self.answers.get_mut(self.current_answer)
        {
            *chart = match chart {
                Some(_) => None,
                None => Some(cx.new(|cx| ChartView::new(grid.clone(), cx))),
            };
            cx.notify();
        }
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        if let Some(Answer { shown: Shown::Rows { export, .. }, .. }) = self.answers.get(self.current_answer)
        {
            export.update(cx, |export, cx| export.choose_file_and_format(cx));
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_empty = self.statements.is_empty();
        let is_running = self.run.is_some();
        let run = if let Some(run) = &self.run {
            Button::new("stop-query")
                .outline()
                .icon(IconName::Square)
                .label("Stop")
                .loading(run.is_stopping)
                .tooltip_with_action("Stop on the server", &StopQuery, Some(KEY_CONTEXT))
                .on_click(cx.listener(|tab, _, window, cx| tab.stop(window, cx)))
        } else {
            Button::new("run-query")
                .primary()
                .label("Run")
                .disabled(is_empty)
                .tooltip_with_action(
                    "The statement at the cursor, or the selection",
                    &RunQuery,
                    Some(KEY_CONTEXT),
                )
                .on_click(cx.listener(|tab, _, window, cx| tab.run_current(window, cx)))
        };
        let run_all = Button::new("run-all")
            .outline()
            .small()
            .label("Run all")
            .disabled(self.statements.len() < 2 || is_running)
            .tooltip_with_action("Every statement, one after the other", &RunAll, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.run_all(window, cx)));
        let explain = self.can_explain().then(|| {
            Button::new("explain-query")
                .ghost()
                .small()
                .label("Explain")
                .disabled(is_empty || is_running)
                .tooltip_with_action("How the server would run it", &ExplainQuery, Some(KEY_CONTEXT))
                .on_click(cx.listener(|tab, _, window, cx| tab.explain(Measure::Estimate, window, cx)))
        });
        let saved = Button::new("saved-queries")
            .ghost()
            .small()
            .label("Saved")
            .tooltip_with_action("Saved queries", &ShowSaved, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.show_saved(window, cx)));
        let history = Button::new("query-history")
            .ghost()
            .small()
            .label("History")
            .tooltip_with_action("Earlier queries", &ShowHistory, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.show_history(window, cx)));
        bar(cx)
            .border_t_1()
            .child(run.small())
            .child(run_all)
            .children(explain)
            .child(div().flex_1())
            .child(saved)
            .child(history)
            .child(self.render_save(cx))
            .children(self.engine().speaks_sql().then(|| self.render_menu(cx)))
    }

    /// The name of the saved query and the button that writes it down.
    fn render_save(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let text = self.text(cx);
        let is_saved = self.saved.as_ref().is_some_and(|(_, saved_text)| *saved_text == text);
        let name = self.saved_as().map(|name| {
            let name = Label::new(name.to_owned()).id("query-saved-as").truncate();
            div().max_w(px(180.)).text_xs().text_color(cx.theme().muted_foreground).child(name)
        });
        let save = Button::new("save")
            .outline()
            .small()
            .label("Save")
            .disabled(is_saved || text.trim().is_empty())
            .tooltip_with_action("Save this query", &SaveQuery, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.save(window, cx)));
        h_flex().min_w_0().gap_2().children(name).child(save)
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let focus = self.text.focus_handle(cx);
        let can_explain = self.can_explain();
        let button = Button::new("query-menu").ghost().small().icon(IconName::Ellipsis).tooltip("More");
        button.dropdown_menu(move |menu, _, _| {
            let menu = menu
                .action_context(focus.clone())
                .menu("Format", Box::new(FormatQuery))
                .menu("Comment lines", Box::new(ToggleComment));
            if can_explain { menu.separator().menu("Run and explain", Box::new(ExplainAndRun)) } else { menu }
        })
    }

    fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        if let Some(answer) = self.answers.get_mut(self.current_answer) {
            answer.is_pinned = !answer.is_pinned;
            cx.notify();
        }
    }

    /// What belongs to the answer in front, at the end of the tabs.
    fn render_answer_tools(&self, answer: &Answer, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pin = matches!(answer.shown, Shown::Rows { .. } | Shown::Plan(_)).then(|| {
            Button::new("pin-answer")
                .ghost()
                .small()
                .icon(IconName::Pin)
                .selected(answer.is_pinned)
                .tooltip(if answer.is_pinned { "Unpin" } else { "Pin, so the next run keeps it" })
                .on_click(cx.listener(|tab, _, _, cx| tab.toggle_pin(cx)))
        });
        let (chart, export) = match &answer.shown {
            Shown::Rows { chart, export, .. } => {
                let chart = Button::new("toggle-chart")
                    .ghost()
                    .small()
                    .icon(IconName::ChartLine)
                    .selected(chart.is_some())
                    .tooltip("Chart")
                    .on_click(cx.listener(|tab, _, _, cx| tab.toggle_chart(cx)));
                (Some(chart), Some(export.clone()))
            }
            _ => (None, None),
        };
        let status = Label::new(answer.status.clone()).id("query-status");
        h_flex()
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .child(status.text_xs().text_color(cx.theme().muted_foreground))
            .children(pin)
            .children(chart)
            .children(export)
    }

    fn render_answers(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.answers.get(self.current_answer);
        let strip = current.map(|answer| {
            let heads = self.answers.iter().enumerate();
            let heads = heads.map(|(index, answer)| TabHead::new().label(answer.title(index + 1)));
            TabBar::new("answers")
                .underline()
                .small()
                .menu(self.answers.len() > 5)
                .selected_index(self.current_answer)
                // The left edge of the other bars.
                .prefix(div().w_2p5())
                .children(heads.collect::<Vec<_>>())
                .suffix(self.render_answer_tools(answer, cx))
                .on_click(cx.listener(|tab, index: &usize, _, cx| {
                    tab.current_answer = *index;
                    cx.notify();
                }))
        });
        let fix = Button::new("fix-query")
            .outline()
            .small()
            .label("Fix with Claude")
            .on_click(cx.listener(|tab, _, _, cx| tab.ask("Fix this query.".into(), cx)));
        let review = Button::new("run-and-change")
            .outline()
            .small()
            .icon(IconName::Pencil)
            .label("Run and change data")
            .on_click(cx.listener(|tab, _, window, cx| tab.open_review(window, cx)));
        let current = current.map(|answer| {
            let button = match answer.shown {
                Shown::NeedsReview => self.paused.is_some().then_some(review),
                _ => Some(fix),
            };
            answer.render(button.map(IntoElement::into_any_element), cx)
        });
        v_flex()
            .size_full()
            .bg(theme::well())
            .children(strip)
            .child(div().flex_1().min_h_0().children(current))
    }

    fn render_margin(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut lines: Vec<usize> = self.statements.iter().map(|placed| placed.line).collect();
        lines.dedup();
        let tab = cx.entity().downgrade();
        let on_run = Rc::new(move |line, window: &mut Window, cx: &mut App| {
            _ = tab.update(cx, |tab, cx| tab.run_line(line, window, cx));
        });
        RunMargin { editor: self.text.clone(), lines, is_running: self.run.is_some(), on_run }.render()
    }

    // For tests

    pub fn answer_count(&self) -> usize {
        if self.run.is_some() { 0 } else { self.answers.len() }
    }
}

/// Sends one statement. Without an approval it only reads.
async fn send(
    server: &Server,
    job: &Job,
    permission: Permission,
    max_rows: usize,
) -> anyhow::Result<Changed> {
    let result = match permission {
        Permission::ChangeData(approval) => return server.run_and_change(approval, max_rows).await,
        Permission::ReadOnly if job.values.is_empty() => server.run(&job.statement, max_rows).await?,
        Permission::ReadOnly => {
            let result = server.run_bound(&job.statement, &job.values, max_rows).await;
            // shortcut: the review cannot show bound values, allow it once a `Change` can carry them
            result.map_err(|error| match error.is::<NeedsApproval>() {
                true => anyhow!("This may change data, which works only with the values written in the text"),
                false => error,
            })?
        }
    };
    Ok(Changed { result, affected_rows: None })
}

/// MySQL and PostgreSQL send their plan as text in the first column.
fn plan_text(result: &QueryResult) -> String {
    let lines = result.rows.iter().filter_map(|row| row.first()?.as_deref());
    lines.collect::<Vec<_>>().join("\n")
}

fn describe_entry(entry: &Entry, now: u64) -> Pick {
    let age = history::age(entry.time, now);
    let outcome = match (&entry.error, entry.rows) {
        (Some(error), _) => error.split_whitespace().collect::<Vec<_>>().join(" "),
        (None, Some(rows)) => format!("{} in {} ms", format_row_count(rows, false, None), entry.milliseconds),
        (None, None) => format!("{} ms", entry.milliseconds),
    };
    let place = if entry.database.is_empty() { String::new() } else { format!("{}, ", entry.database) };
    Pick {
        title: entry.statement.split_whitespace().collect::<Vec<_>>().join(" ").into(),
        detail: format!("{age}, {place}{outcome}").into(),
        is_failed: entry.error.is_some(),
        button: None,
    }
}

fn confirm_deleting(name: String, saved: SavedQueries, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (deleted, saved) = (name.clone(), saved.clone());
        alert
            .title(format!("Delete {name}?"))
            .description("The file is deleted too.")
            .show_cancel(true)
            .ok_text("Delete")
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                if let Err(error) = saved.delete(&deleted) {
                    window.push_notification(Notification::error(format!("{error:#}")), cx);
                }
                true
            })
    });
}

/// As one edit, so one undo takes it back.
fn replace_range(
    editor: &mut EditorState,
    range: Range<usize>,
    text: String,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let end = range.start + text.len();
    editor.set_selected_range(range.clone(), cx);
    editor.replace(text, window, cx);
    editor.set_selected_range(range.start..end, cx);
}

fn example(engine: Engine) -> &'static str {
    match engine {
        Engine::Redis => "HGETALL user:1",
        Engine::Qdrant => "GET /collections",
        Engine::Cassandra => "select * from system.local",
        Engine::Elasticsearch => "GET /_cat/indices",
        Engine::MongoDb => r#"{"find": "users", "limit": 20}"#,
        _ => "select 1",
    }
}

impl Render for QueryTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = Editor::new(&self.text)
            .appearance(false)
            .aria_label("Query")
            .h(relative(1.))
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone());
        let editor = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(div().size_full().pl(margin::WIDTH).child(editor))
            .child(self.render_margin(cx));
        let written =
            v_flex().size_full().child(editor).child(self.parameters.clone()).child(self.render_toolbar(cx));
        let panes = v_resizable("query-panes")
            .child(resizable_panel().size(px(220.)).size_range(px(120.)..px(640.)).child(written))
            .child(resizable_panel().child(self.render_answers(cx)));
        v_flex()
            .size_full()
            .key_context(KEY_CONTEXT)
            .capture_action(cx.listener(Self::on_tab))
            .on_action(cx.listener(|tab, _: &RunQuery, window, cx| tab.run_current(window, cx)))
            .on_action(cx.listener(|tab, _: &RunAll, window, cx| tab.run_all(window, cx)))
            .on_action(cx.listener(|tab, _: &StopQuery, window, cx| tab.stop(window, cx)))
            .on_action(
                cx.listener(|tab, _: &ExplainQuery, window, cx| tab.explain(Measure::Estimate, window, cx)),
            )
            .on_action(
                cx.listener(|tab, _: &ExplainAndRun, window, cx| tab.explain(Measure::Run, window, cx)),
            )
            .on_action(cx.listener(|tab, _: &FormatQuery, window, cx| tab.format(window, cx)))
            .on_action(cx.listener(|tab, _: &ToggleComment, window, cx| tab.toggle_comment(window, cx)))
            .on_action(cx.listener(|tab, _: &ExportRows, _, cx| tab.export(cx)))
            .on_action(cx.listener(|tab, _: &SaveQuery, window, cx| tab.save(window, cx)))
            .on_action(cx.listener(|tab, _: &ShowHistory, window, cx| tab.show_history(window, cx)))
            .on_action(cx.listener(|tab, _: &ShowSaved, window, cx| tab.show_saved(window, cx)))
            .child(self.ask_bar.clone())
            .child(div().flex_1().min_h_0().child(panes))
    }
}
