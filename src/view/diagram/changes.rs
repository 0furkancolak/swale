//! From a design to a database: the steps, what each may cost, and the SQL. A person ticks the steps, and the
//! dialog in `view/approval.rs` shows the exact text before any of it runs.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel},
        spinner::Spinner,
        v_flex,
    },
    *,
};

use super::export::script;
use crate::{
    db::Server,
    diagram::{
        changes::{Answer, Difference, Rename, Risk, Step, as_one_text, compare},
        model::Design,
        read::read_database,
        sql::Dialect,
    },
    guard::{Approval, Author, Change, Undo},
    runtime, theme,
    undo::{Loss, Outlook},
    view::{
        approval,
        parts::{bar, error_text, message, retry_button, sql},
    },
};

/// Tables were made, changed or dropped, so what the tree shows is old.
pub struct StructureChanged;

enum State {
    Comparing { _task: Task<()> },
    Failed(String),
    Compared(Compared),
}

struct Compared {
    difference: Difference,
    /// One for each step.
    is_chosen: Vec<bool>,
    /// What is in the database and cannot be compared.
    notices: Vec<String>,
}

pub struct ChangesView {
    design: Design,
    dialect: Dialect,
    /// None compares with an empty database.
    server: Option<Arc<Server>>,
    /// Claude wrote at least a part of the design, which the review says.
    is_claudes: bool,
    answers: Vec<Answer>,
    state: State,
    is_running: bool,
    /// Why the last run failed.
    error: Option<String>,
}

impl EventEmitter<StructureChanged> for ChangesView {}

impl ChangesView {
    pub fn new(
        design: Design,
        dialect: Dialect,
        server: Option<Arc<Server>>,
        is_claudes: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = State::Failed(String::new());
        let mut view = Self {
            design,
            dialect,
            server,
            is_claudes,
            answers: Vec::new(),
            state,
            is_running: false,
            error: None,
        };
        view.compare(cx);
        view
    }

    fn compare(&mut self, cx: &mut Context<Self>) {
        let (server, design) = (self.server.clone(), self.design.clone());
        let (dialect, answers) = (self.dialect, self.answers.clone());
        let compared =
            runtime::spawn(cx, async move { compare_with(server, design, dialect, answers).await });
        let task = cx.spawn(async move |view, cx| {
            let compared = compared.await;
            _ = view.update(cx, |view, cx| {
                view.state = match compared {
                    Ok((dialect, compared)) => {
                        view.dialect = dialect;
                        State::Compared(compared)
                    }
                    Err(error) => State::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        });
        self.state = State::Comparing { _task: task };
        cx.notify();
    }

    /// The statements of the ticked steps. Err while a question is open.
    pub fn statements(&self) -> Result<Vec<String>, String> {
        let State::Compared(compared) = &self.state else { return Err(String::new()) };
        if !compared.difference.questions.is_empty() {
            return Err(tr!("Answer the questions about names first."));
        }
        compared.difference.sql(&compared.is_chosen).map_err(|error| format!("{error:#}"))
    }

    /// The ticked steps that take data with them.
    fn chosen_losses(&self) -> Vec<String> {
        let State::Compared(compared) = &self.state else { return Vec::new() };
        let steps = compared.difference.steps.iter().zip(&compared.is_chosen);
        let losses = steps.filter(|(step, is_chosen)| **is_chosen && matches!(step.risk, Risk::LosesData(_)));
        losses.map(|(step, _)| step.title.clone()).collect()
    }

    fn answer(&mut self, rename: Rename, is_same: bool, cx: &mut Context<Self>) {
        self.answers.push(Answer { rename, is_same });
        self.compare(cx);
    }

    fn choose(&mut self, step: usize, is_chosen: bool, cx: &mut Context<Self>) {
        if let State::Compared(compared) = &mut self.state {
            compared.is_chosen[step] = is_chosen;
            cx.notify();
        }
    }

    // Running

    /// Opens the review of the ticked steps. Only its button makes them run.
    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(server), Ok(statements)) = (self.server.clone(), self.statements()) else { return };
        if statements.is_empty() {
            return;
        }
        let undo =
            if self.dialect.changes_structure_in_a_transaction() { Undo::RolledBack } else { Undo::Stays };
        let author = if self.is_claudes { Author::Assistant } else { Author::Person };
        let change = Change {
            statements: vec![as_one_text(&statements, self.dialect)],
            rows: None,
            // One text may drop several tables, so the name to type is that of the database.
            table: None,
            undo,
            author,
            outlook: Outlook::CannotBeUndone(Loss {
                reason: tr!("Swale cannot undo a change of the structure yet."),
                lost: self.chosen_losses(),
                needs_room: false,
            }),
            more: None,
        };
        let view = cx.entity().downgrade();
        approval::ask(change, &server, window, cx, move |approval, _, cx| {
            _ = view.update(cx, |view, cx| view.run(approval, cx));
        });
    }

    fn run(&mut self, approval: Approval, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else { return };
        self.is_running = true;
        self.error = None;
        let changed = runtime::spawn(cx, async move { server.run_and_change(approval, 1).await });
        cx.spawn(async move |view, cx| {
            let changed = changed.await;
            _ = view.update(cx, |view, cx| {
                view.is_running = false;
                view.error = changed.err().map(|error| {
                    let rest = if view.dialect.changes_structure_in_a_transaction() {
                        tr!("Nothing was changed.")
                    } else {
                        tr!("What ran before it stays. The steps below are what is left.")
                    };
                    format!("{error:#}. {rest}")
                });
                view.answers.clear();
                cx.emit(StructureChanged);
                // Shows what is left, which is nothing when all went well.
                view.compare(cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn ask_for_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Name of the new database")));
        let view = cx.entity().downgrade();
        field.focus_handle(cx).focus(window, cx);
        window.open_dialog(cx, move |dialog, _, _| {
            let (view, typed) = (view.clone(), field.clone());
            dialog
                .title(tr!("New database"))
                .w(px(420.))
                .child(Input::new(&field).id("database-name").aria_label(tr!("Name")))
                // This only opens the review.
                .on_ok(move |_, window, cx| {
                    let name = typed.read(cx).value().trim().to_owned();
                    if name.is_empty() {
                        return false;
                    }
                    let view = view.clone();
                    window.defer(cx, move |window, cx| {
                        _ = view.update(cx, |view, cx| view.review_database(name, window, cx));
                    });
                    true
                })
        });
    }

    fn review_database(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else { return };
        let change = Change {
            statements: vec![format!("CREATE DATABASE {}", self.dialect.quote(&name))],
            rows: None,
            table: None,
            undo: Undo::Stays,
            author: Author::Person,
            outlook: Outlook::lost(tr!("Swale cannot take back a new database, only drop it.")),
            more: None,
        };
        let view = cx.entity().downgrade();
        approval::ask(change, &server, window, cx, move |approval, _, cx| {
            _ = view.update(cx, |view, cx| view.create_database(name, approval, cx));
        });
    }

    /// Makes the database and goes on with it, so the next review fills it with tables.
    fn create_database(&mut self, name: String, approval: Approval, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else { return };
        let Some(place) = approval::place_of(&server, cx) else { return };
        self.is_running = true;
        self.error = None;
        let opened = runtime::spawn(cx, {
            let (connection, name) = (place.connection.clone(), name.clone());
            async move {
                server.run_and_change(approval, 1).await?;
                let opened = connection.open(&name).await;
                opened.with_context(|| said!("%{name} was made, but it does not open", name))
            }
        });
        cx.spawn(async move |view, cx| {
            let opened = opened.await;
            _ = view.update(cx, |view, cx| {
                view.is_running = false;
                // It may be there although it does not open.
                cx.emit(StructureChanged);
                match opened {
                    Ok(server) => {
                        approval::opened(&server, place.of_database(name), cx);
                        view.server = Some(server);
                        view.answers.clear();
                        view.compare(cx);
                    }
                    Err(error) => view.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // Rendering

    fn render_strip(&self, statements: Option<String>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let note = if self.dialect.changes_structure_in_a_transaction() {
            tr!("Runs as one transaction: all of it, or nothing.")
        } else {
            tr!("This engine commits each statement by itself. If one fails, those before it stay.")
        };
        let view = cx.entity().downgrade();
        let current = self.dialect;
        // With a server the engine is known.
        let engine = self.server.is_none().then(|| {
            let button = Button::new("dialect").ghost().small().label(current.label()).dropdown_caret(true);
            button.dropdown_menu(move |menu, _, _| {
                Dialect::ALL.into_iter().fold(menu, |menu, dialect| {
                    let view = view.clone();
                    let item = PopupMenuItem::new(dialect.label()).checked(dialect == current);
                    menu.item(item.on_click(move |_, _, cx| {
                        _ = view.update(cx, |view, cx| {
                            view.dialect = dialect;
                            view.answers.clear();
                            view.compare(cx);
                        });
                    }))
                })
            })
        });
        let copy =
            Button::new("copy-sql").ghost().small().label(tr!("Copy SQL")).disabled(statements.is_none());
        let has_statements = statements.is_some();
        let copy = copy.on_click(move |_, _, cx| {
            if let Some(statements) = &statements {
                cx.write_to_clipboard(ClipboardItem::new_string(statements.clone()));
            }
        });
        let is_busy = self.is_running || matches!(self.state, State::Comparing { .. });
        let place = self.server.as_ref().and_then(|server| approval::place_of(server, cx));
        let database = place.map(|place| div().child(approval::visible(&place.database)));
        let has_databases = self.server.as_ref().is_some_and(|server| !server.engine().is_file());
        let new_database = has_databases.then(|| {
            Button::new("new-database")
                .ghost()
                .small()
                .label(tr!("New database…"))
                .disabled(is_busy)
                .on_click(cx.listener(|view, _, window, cx| view.ask_for_database(window, cx)))
        });
        let review = self.server.is_some().then(|| {
            let button = Button::new("review-changes").primary().small().label(tr!("Review and run…"));
            button
                .loading(self.is_running)
                .disabled(is_busy || !has_statements)
                .on_click(cx.listener(|view, _, window, cx| view.review(window, cx)))
        });
        let muted = cx.theme().muted_foreground;
        bar(cx)
            .children(engine)
            .children(database)
            .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(note))
            .children(new_database)
            .child(copy)
            .children(review)
    }

    fn render_question(
        &self,
        position: usize,
        question: &Rename,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (from, to) = match question {
            Rename::Table { from, to } => (from.to_string(), to.to_string()),
            Rename::Column { table, from, to } => (format!("{table}.{from}"), to.clone()),
        };
        let button = |id: &'static str, label: String, is_same: bool| {
            let question = question.clone();
            Button::new((id, position))
                .outline()
                .small()
                .label(label)
                .on_click(cx.listener(move |view, _, _, cx| view.answer(question.clone(), is_same, cx)))
        };
        v_flex()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(tr!("Is %{to} the new name of %{from}?", to, from))
            .child(h_flex().gap_2().child(button("renamed", tr!("Yes, rename it"), true)).child(button(
                "not-renamed",
                tr!("No, they are different"),
                false,
            )))
    }

    fn render_step(
        &self,
        position: usize,
        step: &Step,
        is_chosen: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let (risk, color) = match &step.risk {
            Risk::None => (None, colors.foreground),
            Risk::MayFail(reason) => (Some(reason), theme::number()),
            Risk::LosesData(reason) => (Some(reason), colors.danger),
            Risk::Impossible(reason) => (Some(reason), colors.muted_foreground),
        };
        let title_color = if step.is_possible() { colors.foreground } else { colors.muted_foreground };
        let choice = Checkbox::new(("step", position))
            .checked(is_chosen && step.is_possible())
            .disabled(!step.is_possible())
            .accessibility_label(step.title.clone())
            .on_change(
                cx.listener(move |view, is_chosen: &bool, _, cx| view.choose(position, *is_chosen, cx)),
            );
        let words = v_flex()
            .flex_1()
            .min_w_0()
            .child(div().text_color(title_color).child(step.title.clone()))
            .children(risk.map(|risk| div().text_xs().text_color(color).child(risk.clone())));
        h_flex().items_start().px_3().py_1().gap_2().child(div().pt(px(2.)).child(choice)).child(words)
    }

    fn render_compared(
        &self,
        compared: &Compared,
        statements: &Result<Vec<String>, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if compared.difference.is_empty() {
            return message(
                tr!("Nothing to change"),
                tr!("The database already looks like this design."),
                cx,
            )
            .into_any_element();
        }
        let questions = compared.difference.questions.iter().enumerate();
        let questions: Vec<_> =
            questions.map(|(position, question)| self.render_question(position, question, cx)).collect();
        let steps = compared.difference.steps.iter().zip(&compared.is_chosen).enumerate();
        let steps: Vec<_> = steps
            .map(|(position, (step, is_chosen))| self.render_step(position, step, *is_chosen, cx))
            .collect();
        let muted = cx.theme().muted_foreground;
        let notices = compared.notices.iter().take(100).cloned();
        let notices = notices.map(|notice| div().px_3().py_1().text_xs().text_color(muted).child(notice));
        let steps = v_flex()
            .id("steps")
            .size_full()
            .overflow_y_scroll()
            .text_sm()
            .children(questions)
            .child(v_flex().py_2().children(steps))
            .children(notices);
        let text = match statements {
            Ok(statements) if statements.is_empty() => {
                div().text_color(muted).child(tr!("Nothing is ticked."))
            }
            Ok(statements) => div().child(sql(script(statements).into(), cx)),
            Err(reason) => div().text_color(muted).child(reason.clone()),
        };
        let text = div()
            .id("statements")
            .size_full()
            .p_3()
            .overflow_y_scroll()
            .bg(theme::well())
            .text_sm()
            .font_family(cx.theme().mono_font_family.clone())
            .child(text);
        h_resizable("change-panes")
            .child(resizable_panel().size(px(480.)).size_range(px(280.)..px(900.)).child(steps))
            .child(resizable_panel().child(text))
            .into_any_element()
    }
}

/// Reads the database as it is now. With it comes the dialect of its server.
async fn compare_with(
    server: Option<Arc<Server>>,
    design: Design,
    dialect: Dialect,
    answers: Vec<Answer>,
) -> Result<(Dialect, Compared)> {
    let (live, notices, dialect) = match &server {
        None => (Design::default(), Vec::new(), dialect),
        Some(server) => {
            let database = read_database(server).await?;
            let engine = server.engine().label();
            let dialect = database
                .dialect
                .with_context(|| said!("Swale cannot write tables for %{engine} yet", engine))?;
            (database.design, database.notices, dialect)
        }
    };
    let mut difference = compare(&live, &design, dialect, &answers)?;
    if let Some(server) = &server {
        for (step, query) in difference.empty_value_queries() {
            // Without an answer the step keeps its warning.
            if let Ok(found) = server.run(&query, 1).await {
                difference.found_empty_values(step, !found.rows.is_empty());
            }
        }
    }
    let is_chosen = difference.steps.iter().map(Step::is_chosen_at_first).collect();
    Ok((dialect, Compared { difference, is_chosen, notices }))
}

impl Render for ChangesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let statements = self.statements();
        let copied = statements.as_ref().ok().filter(|statements| !statements.is_empty());
        let copied = copied.map(|statements| script(statements));
        let content = match &self.state {
            State::Comparing { .. } => {
                h_flex().size_full().justify_center().child(Spinner::new()).into_any_element()
            }
            State::Failed(error) => message(tr!("The design cannot be compared"), error.clone(), cx)
                .child(retry_button(cx.listener(|view, _, _, cx| view.compare(cx))))
                .into_any_element(),
            State::Compared(compared) => self.render_compared(compared, &statements, cx),
        };
        let error = self.error.clone().map(|error| {
            let line = div().p_3().border_b_1().border_color(cx.theme().border);
            line.child(error_text("run-error", error, cx))
        });
        v_flex()
            .size_full()
            .child(self.render_strip(copied, cx))
            .children(error)
            .child(div().flex_1().min_h_0().child(content))
    }
}
