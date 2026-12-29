//! One query tab: the editor, what runs, and what came back.

use std::{
    collections::VecDeque,
    ops::Range,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Enter, IndentInline, InputEvent, TabSize},
        label::Label,
        menu::DropdownMenu as _,
        notification::Notification,
        resizable::{h_resizable, resizable_panel, v_resizable},
        tab::{Tab as TabHead, TabBar},
        v_flex,
    },
    *,
};

use super::{
    Place,
    answer::{Answer, Shown},
    chart::ChartView,
    files::{QueryFiles, ask_for_name, confirm_deleting},
    margin::{self, RunMargin},
    origin::Origin,
    parameters::{Filled, Parameters},
    pick::{Pick, PickList},
    review::{review, review_all},
};
use crate::{
    assistant::{
        Question,
        program::{self, Agent},
        session::Session,
    },
    db::{Engine, QueryResult, Server, edit::Changed},
    guard::{Approval, Approvals, Author, Class, NeedsApproval, classify},
    language::in_english,
    runtime,
    schema::{Schema, read_schema},
    settings::Settings,
    theme,
    view::{
        approval,
        ask_bar::{AskBar, Requested, Written},
        completion::Completion,
        export_button::{ExportButton, ExportRows},
        format::{format_changed_rows, format_row_count},
        grid::{Grid, new_grid_state, replace_grid},
        menus::key,
        parts::bar,
        settings,
        sql_colors::color_sql,
        terminal::TerminalView,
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
/// How often the file is looked at while Claude is open.
const LOOK_EVERY: Duration = Duration::from_millis(500);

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
    /// Claude wrote the file, and nothing in the editor is lost by showing it.
    FileChanged,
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
    /// For the statements that change data, after one review of them all.
    approvals: Approvals,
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

/// Claude Code, Codex or Cursor beside the query. Dropping it ends the program.
struct OpenClaude {
    agent: Agent,
    view: Entity<TerminalView>,
    session: Session,
    _changes: Subscription,
    _looking: Task<()>,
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
    files: Entity<QueryFiles>,
    claude: Option<OpenClaude>,
    /// Until Claude is open.
    _opening_claude: Task<()>,
    /// What Claude wrote into the file while the person changed the query too.
    other_text: Option<SharedString>,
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
        None => tr!("Query %{number}", number).into(),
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
        files: Entity<QueryFiles>,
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
            cx.subscribe_in(&ask_bar, window, |tab, _, Requested(request), window, cx| {
                tab.ask(request.clone(), window, cx)
            }),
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
            files,
            claude: None,
            _opening_claude: Task::ready(()),
            other_text: None,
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
        self.ask_bar.update(cx, |bar, cx| bar.read_choices(cx));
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
    fn ask(&mut self, request: String, window: &mut Window, cx: &mut Context<Self>) {
        let failed = self.answers.get(self.current_answer).and_then(|answer| match &answer.shown {
            // Of several statements, only one failed.
            Shown::Failed(error) => {
                let error = in_english(|| format!("{error:#}"));
                Some(match self.statements.len() {
                    0 | 1 => error,
                    _ => format!("{error}\n\nIt was about this statement:\n{}", answer.statement),
                })
            }
            _ => None,
        });
        let query = self.text(cx).trim().to_owned();
        let question = Question { request, query, query_error: failed };
        if program::chosen().is_some() {
            self.ask_bar.update(cx, |bar, cx| bar.set_request("", window, cx));
            return self.open_claude(Some(question), window, cx);
        }
        self.ask_bar.update(cx, |bar, cx| bar.ask(question, cx));
    }

    /// For a question that is not about the query in the editor.
    pub fn ask_about(&mut self, request: String, window: &mut Window, cx: &mut Context<Self>) {
        let question = Question { request, query: String::new(), query_error: None };
        if program::chosen().is_some() {
            return self.open_claude(Some(question), window, cx);
        }
        self.ask_bar.update(cx, |bar, cx| {
            bar.set_request(&question.request, window, cx);
            bar.ask(question, cx);
        });
    }

    /// Opens the chosen program beside the query, on its file. When it is open, it gets the question there.
    fn open_claude(&mut self, question: Option<Question>, window: &mut Window, cx: &mut Context<Self>) {
        let file = match self.save_for_claude(cx) {
            Ok(file) => file,
            Err(error) => return window.push_notification(Notification::error(format!("{error:#}")), cx),
        };
        if let Some(claude) = self
            .claude
            .as_ref()
            .filter(|claude| Some(claude.agent) == program::chosen() && !claude.view.read(cx).has_ended())
        {
            let asked = question.map_or(Ok(()), |question| {
                claude.session.ask(&file, &question).map(|prompt| claude.view.read(cx).send(&prompt))
            });
            if let Err(error) = asked {
                window.push_notification(Notification::error(format!("{error:#}")), cx);
            }
            return claude.view.focus_handle(cx).focus(window, cx);
        }
        self.claude = None;
        let server = self.place.server.clone();
        // Read each time, so that a table made a minute ago is known.
        let schema = runtime::spawn_while_wanted(cx, async move { read_schema(&server).await });
        self._opening_claude = cx.spawn_in(window, async move |tab, cx| {
            let schema = schema.await;
            _ = tab.update_in(cx, |tab, window, cx| {
                let started = schema.and_then(|schema| tab.start_claude(&schema, &file, question, cx));
                match started {
                    Ok(view) => view.focus_handle(cx).focus(window, cx),
                    Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn start_claude(
        &mut self,
        schema: &Schema,
        file: &str,
        question: Option<Question>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<Entity<TerminalView>> {
        let agent = program::chosen().context(said!("No program was found to ask"))?;
        let program = agent.path().with_context(|| agent.not_found())?;
        let place = approval::place_of(&self.place.server, cx).context(said!("This connection is gone"))?;
        let session = Session::new(self.saved_queries().folder(), &place.connection.id, &place.database);
        session.describe(self.engine(), &schema.describe())?;
        let prompt = question.map(|question| session.ask(file, &question)).transpose()?;
        let view = TerminalView::start(session.program(agent, &program, prompt)?, cx)?;
        let looking = cx.spawn(async move |tab, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                let Ok(Some(read)) = tab.update(cx, |tab, cx| {
                    tab.files.update(cx, |files, cx| files.reload(cx));
                    let (saved, name) = (tab.saved_queries(), tab.saved_as()?.to_owned());
                    Some(runtime::spawn_blocking(cx, move || Ok((saved.read(&name)?, name))))
                }) else {
                    return;
                };
                // It can be gone for a moment while another program writes it.
                let Ok((text, name)) = read.await else { continue };
                let shown = tab.update(cx, |tab, cx| tab.on_file_read(&name, text.into(), cx));
                if shown.is_err() {
                    return;
                }
            }
        });
        self.claude = Some(OpenClaude {
            agent,
            _changes: cx.observe(&view, |_, _, cx| cx.notify()),
            view: view.clone(),
            session,
            _looking: looking,
        });
        Ok(view)
    }

    /// Claude works on the file, so that has to hold what the person sees. Gives its name in the folder.
    fn save_for_claude(&mut self, cx: &mut Context<Self>) -> anyhow::Result<String> {
        let name = match self.saved_as() {
            Some(name) => name.to_owned(),
            None => self.saved_queries().free_name(&title(self.number, None))?,
        };
        let text = self.text(cx);
        if self.saved.as_ref().is_none_or(|(_, saved_text)| *saved_text != text) {
            self.save_as(&name, cx)?;
        }
        Ok(format!("{name}.sql"))
    }

    fn on_file_read(&mut self, name: &str, text: SharedString, cx: &mut Context<Self>) {
        let shown = self.text(cx);
        // Saved under another name, or saved meanwhile, or as it was.
        let Some((_, saved_text)) = self.saved.as_mut().filter(|(saved_as, _)| saved_as == name) else {
            return;
        };
        if *saved_text == text {
            return;
        }
        let was_changed = shown != *saved_text;
        *saved_text = text.clone();
        self.other_text = (shown != text).then_some(text);
        if !was_changed {
            cx.emit(QueryEvent::FileChanged);
        }
        cx.notify();
    }

    /// Shows what is in the file. An edit like any other, so undo brings back what was there.
    pub fn take_text_of_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.other_text.take() else { return };
        self.origin = Origin::claude_wrote(text.to_string(), cx);
        self.text.update(cx, |editor, cx| editor.replace_all(text, window, cx));
        self.on_text_change(window, cx);
    }

    fn close_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.claude = None;
        self.focus(window, cx);
        cx.notify();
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
            let advice = tr!("Select at most %{count} statements to run at once.", count = MAX_STATEMENTS);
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
        let approvals = Approvals::default();
        self.run = Some(Run { waiting, approvals, rows_each, is_stopping: false, _task: Task::ready(()) });
        self.run_next(window, cx);
    }

    fn run_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else { return };
        let Some(job) = run.waiting.pop_front() else {
            self.run = None;
            return cx.notify();
        };
        let approval = run.approvals.next_for(&job.statement);
        self.run_job(job, approval.map_or(Permission::ReadOnly, Permission::ChangeData), window, cx);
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
        let engine = self.engine();
        let Some(paused) = &mut self.paused else { return };
        let mut statements = vec![paused.job.statement.clone()];
        // On a development database each goes on by itself. Its undo then knows what the ones before it did.
        if !approval::place_of(&server, cx).is_some_and(|place| place.is_development()) {
            let waiting = paused.waiting.iter().filter(|job| job.values.is_empty());
            let changing = waiting.filter(|job| classify(engine, &job.statement) != Class::Reads);
            statements.extend(changing.map(|job| job.statement.clone()));
        }
        let is_claudes = statements.iter().any(|statement| self.origin.is_claude(statement));
        let author = if is_claudes { Author::Assistant } else { Author::Person };
        let tab = cx.entity().downgrade();
        let go_on = move |approvals, window: &mut Window, cx: &mut App| {
            _ = tab.update(cx, |tab, cx| tab.go_on(approvals, window, cx));
        };
        paused._opening = if statements.len() > 1 {
            review_all(statements, author, server, window, cx, go_on)
        } else {
            review(statements.remove(0), author, server, window, cx, move |approval, window, cx| {
                go_on(Approvals::one(approval), window, cx);
            })
        };
    }

    /// The first approval is for the statement of the paused run. `Server` sends what was approved, and nothing else.
    fn go_on(&mut self, mut approvals: Approvals, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Paused { job, waiting, rows_each, .. }) = self.paused.take() else { return };
        let Some(approval) = approvals.next_for(&job.statement) else { return };
        self.run = Some(Run { waiting, approvals, rows_each, is_stopping: false, _task: Task::ready(()) });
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
        let mut status = tr!("%{milliseconds} ms", milliseconds);
        let shown = match result {
            Ok(Changed { result, .. }) if purpose == Purpose::Plan => {
                match read_plan(&plan_text(&result), self.engine()) {
                    Ok(steps) => Shown::Plan(steps),
                    Err(error) => Shown::Failed(error),
                }
            }
            Ok(Changed { result, affected_rows }) if result.columns.is_empty() => {
                if let Some(count) = affected_rows {
                    status =
                        tr!("%{rows} in %{milliseconds} ms", rows = format_changed_rows(count), milliseconds);
                }
                Shown::Done
            }
            Ok(Changed { result, .. }) => {
                let rows = format_row_count(result.rows.len(), result.is_cut, None);
                status = tr!("%{rows} in %{milliseconds} ms", rows, milliseconds);
                let grid = cx.new(|cx| new_grid_state(window, cx));
                replace_grid(&grid, Grid::of_result(result, cx), cx);
                let export = cx.new(|_| ExportButton::new(grid.clone(), "query".into()));
                Shown::Rows { grid, chart: None, export }
            }
            Err(_) if is_stopping => Shown::Stopped,
            Err(error) => Shown::Failed(error),
        };
        let error = match &shown {
            Shown::Failed(error) => Some(format!("{error:#}")),
            Shown::Stopped => Some(tr!("Stopped")),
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
                    let text = tr!("The query could not be stopped: %{error}", error = format!("{error:#}"));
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
        list.placeholder = tr!("Search earlier queries");
        list.nothing = tr!("No queries yet");
        list.footer = Some(Rc::new(move |_, _| {
            let tab = tab.clone();
            let clear = Button::new("clear-history").ghost().small().label(tr!("Clear history")).on_click(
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
                .title(tr!("Clear the history?"))
                .description(tr!("Every earlier query of this connection is deleted. Saved queries stay."))
                .show_cancel(true)
                .ok_text(tr!("Clear"))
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
        self.other_text = None;
        self.files.update(cx, |files, cx| files.reload(cx));
        cx.emit(QueryEvent::Changed);
        cx.notify();
    }

    /// Its file has another name now.
    pub fn rename_saved(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        if let Some((name, _)) = self.saved.as_mut().filter(|(name, _)| name == from) {
            *name = to.to_owned();
            cx.emit(QueryEvent::Changed);
            cx.notify();
        }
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
            anyhow::bail!(said!("There is already a query with this name"));
        }
        self.save_as(name, cx)
    }

    fn ask_for_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = cx.entity().downgrade();
        ask_for_name(tr!("Save query"), tr!("Save"), String::new(), window, cx, move |name, cx| {
            tab.update(cx, |tab, cx| tab.save_as_new(name, cx)).unwrap_or(Ok(()))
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
        let files = self.files.clone();
        let describe = move |query: &SavedQuery| {
            let (folder, name) = query.name.rsplit_once('/').unwrap_or(("", &query.name));
            let (deleted, files) = (query.name.clone(), files.clone());
            let delete = Rc::new(move |_: &mut Window, _: &mut App| {
                let (name, files) = (deleted.clone(), files.clone());
                Button::new(SharedString::from(format!("delete-{name}")))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Trash)
                    .tooltip(tr!("Delete"))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        window.close_dialog(cx);
                        confirm_deleting(name.clone(), files.clone(), window, cx);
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
        list.placeholder = tr!("Search saved queries");
        list.nothing = tr!("Nothing saved yet. Press Cmd+S in a query.");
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
            let text = tr!("This text was left as it is, because formatting would change its meaning.");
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
                .label(tr!("Stop"))
                .loading(run.is_stopping)
                .tooltip_with_action(tr!("Stop on the server"), &StopQuery, Some(KEY_CONTEXT))
                .on_click(cx.listener(|tab, _, window, cx| tab.stop(window, cx)))
        } else {
            Button::new("run-query")
                .primary()
                .label(tr!("Run"))
                .disabled(is_empty)
                .tooltip_with_action(
                    tr!("The statement at the cursor, or the selection"),
                    &RunQuery,
                    Some(KEY_CONTEXT),
                )
                .on_click(cx.listener(|tab, _, window, cx| tab.run_current(window, cx)))
        };
        let run_all = Button::new("run-all")
            .outline()
            .small()
            .label(tr!("Run all"))
            .disabled(self.statements.len() < 2 || is_running)
            .tooltip_with_action(tr!("Every statement, one after the other"), &RunAll, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.run_all(window, cx)));
        let explain = self.can_explain().then(|| {
            Button::new("explain-query")
                .ghost()
                .small()
                .label(tr!("Explain"))
                .disabled(is_empty || is_running)
                .tooltip_with_action(tr!("How the server would run it"), &ExplainQuery, Some(KEY_CONTEXT))
                .on_click(cx.listener(|tab, _, window, cx| tab.explain(Measure::Estimate, window, cx)))
        });
        let shows_files = cx.global::<Settings>().shows_query_files;
        let files = Button::new("toggle-query-files")
            .ghost()
            .small()
            .label(tr!("Files"))
            .selected(shows_files)
            .tooltip(if shows_files { tr!("Hide the query files") } else { tr!("Show the query files") })
            .on_click(move |_, window, cx| {
                settings::change(|all| all.shows_query_files = !shows_files, window, cx);
            });
        let history = Button::new("query-history")
            .ghost()
            .small()
            .label(tr!("History"))
            .tooltip_with_action(tr!("Earlier queries"), &ShowHistory, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.show_history(window, cx)));
        // A terminal beside it leaves little room, and German words are long.
        bar(cx)
            .h_auto()
            .min_h_10()
            .py_1()
            .flex_wrap()
            .border_t_1()
            .child(run.small())
            .child(run_all)
            .children(explain)
            .child(div().flex_1())
            .child(files)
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
            div().min_w_0().max_w(px(180.)).text_xs().text_color(cx.theme().muted_foreground).child(name)
        });
        let save = Button::new("save")
            .outline()
            .small()
            .label(tr!("Save"))
            .disabled(is_saved || text.trim().is_empty())
            .tooltip_with_action(tr!("Save this query"), &SaveQuery, Some(KEY_CONTEXT))
            .on_click(cx.listener(|tab, _, window, cx| tab.save(window, cx)));
        h_flex().min_w_0().gap_2().children(name).child(save)
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let focus = self.text.focus_handle(cx);
        let can_explain = self.can_explain();
        let button = Button::new("query-menu").ghost().small().icon(IconName::Ellipsis).tooltip(tr!("More"));
        button.dropdown_menu(move |menu, _, _| {
            let menu = menu
                .action_context(focus.clone())
                .menu(tr!("Format"), Box::new(FormatQuery))
                .menu(tr!("Comment lines"), Box::new(ToggleComment));
            if can_explain {
                menu.separator().menu(tr!("Run and explain"), Box::new(ExplainAndRun))
            } else {
                menu
            }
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
                .tooltip(if answer.is_pinned { tr!("Unpin") } else { tr!("Pin, so the next run keeps it") })
                .on_click(cx.listener(|tab, _, _, cx| tab.toggle_pin(cx)))
        });
        let (chart, export) = match &answer.shown {
            Shown::Rows { chart, export, .. } => {
                let chart = Button::new("toggle-chart")
                    .ghost()
                    .small()
                    .icon(IconName::ChartLine)
                    .selected(chart.is_some())
                    .tooltip(tr!("Chart"))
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
            .primary()
            .small()
            .label(tr!("Fix with AI"))
            .tooltip(tr!("Sends the query and this error"))
            .on_click(cx.listener(|tab, _, window, cx| tab.ask("Fix this query.".into(), window, cx)));
        let review = Button::new("run-and-change")
            .outline()
            .small()
            .icon(IconName::Pencil)
            .label(tr!("Run and change data"))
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

    /// The person and Claude changed the query at the same time. Nothing is lost until the person chooses.
    fn render_choice(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.other_text.as_ref()?;
        let take = Button::new("take-text-of-file")
            .outline()
            .small()
            .label(tr!("Show the new text"))
            .on_click(cx.listener(|tab, _, window, cx| tab.take_text_of_file(window, cx)));
        let keep = Button::new("keep-own-text").ghost().small().label(tr!("Keep mine")).on_click(
            cx.listener(|tab, _, window, cx| {
                tab.other_text = None;
                tab.save(window, cx);
            }),
        );
        let text = tr!("This query was changed in its file while you changed it here.");
        Some(bar(cx).child(div().flex_1().min_w_0().truncate().child(text)).child(take).child(keep))
    }

    fn render_claude(&self, claude: &OpenClaude, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let again = claude.view.read(cx).has_ended().then(|| {
            Button::new("restart-claude")
                .outline()
                .small()
                .label(tr!("Start again"))
                .on_click(cx.listener(|tab, _, window, cx| tab.open_claude(None, window, cx)))
        });
        let close = Button::new("close-claude")
            .ghost()
            .small()
            .icon(IconName::Close)
            .tooltip(tr!("End %{agent}", agent = claude.agent.name()))
            .on_click(cx.listener(|tab, _, window, cx| tab.close_claude(window, cx)));
        v_flex()
            .id("claude")
            .size_full()
            .child(bar(cx).child(div().flex_1().child(claude.agent.name())).children(again).child(close))
            .child(div().flex_1().min_h_0().child(claude.view.clone()))
    }

    /// Beside the query: its files, and Claude under them.
    fn render_side(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shows_files = cx.global::<Settings>().shows_query_files;
        let claude = self.claude.as_ref().map(|claude| self.render_claude(claude, cx).into_any_element());
        self.files.update(cx, |files, _| files.set_current(self.saved_as(), self.number));
        match (shows_files, claude) {
            (true, Some(claude)) => Some(
                v_resizable("query-side")
                    .child(
                        resizable_panel()
                            .size(px(180.))
                            .size_range(px(80.)..px(600.))
                            .child(self.files.clone()),
                    )
                    .child(resizable_panel().child(claude))
                    .into_any_element(),
            ),
            (true, None) => Some(self.files.clone().into_any_element()),
            (false, claude) => claude,
        }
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
                true => anyhow!(said!(
                    "This may change data, which works only with the values written in the text"
                )),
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
        (None, Some(rows)) => tr!(
            "%{rows} in %{milliseconds} ms",
            rows = format_row_count(rows, false, None),
            milliseconds = entry.milliseconds
        ),
        (None, None) => tr!("%{milliseconds} ms", milliseconds = entry.milliseconds),
    };
    let place = if entry.database.is_empty() { String::new() } else { format!("{}, ", entry.database) };
    Pick {
        title: entry.statement.split_whitespace().collect::<Vec<_>>().join(" ").into(),
        detail: format!("{age}, {place}{outcome}").into(),
        is_failed: entry.error.is_some(),
        button: None,
    }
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
            .aria_label(tr!("Query"))
            .h(relative(1.))
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone());
        let editor = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(div().size_full().pl(margin::WIDTH).child(editor))
            .child(self.render_margin(cx));
        let written = v_flex()
            .size_full()
            .children(self.render_choice(cx))
            .child(editor)
            .child(self.parameters.clone())
            .child(self.render_toolbar(cx));
        let panes = v_resizable("query-panes")
            .child(resizable_panel().size(px(220.)).size_range(px(120.)..px(640.)).child(written))
            .child(resizable_panel().child(self.render_answers(cx)));
        let query = v_flex()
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
            .child(div().flex_1().min_h_0().child(panes));
        // Each width is remembered on its own. A terminal needs more room than a list.
        let (id, width) =
            if self.claude.is_some() { ("query-and-claude", 480.) } else { ("query-and-files", 220.) };
        let side = self.render_side(cx).map(|side| {
            resizable_panel().fixed().size(px(width)).size_range(px(160.)..px(1200.)).child(side)
        });
        // `children` takes the place of what was there before, so it gets both.
        h_resizable(id).children([resizable_panel().child(query)].into_iter().chain(side))
    }
}
