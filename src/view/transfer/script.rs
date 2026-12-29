//! A file of SQL statements.

use std::{path::PathBuf, sync::Arc, sync::atomic::Ordering};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    *,
};

use super::{
    super::{
        admin::readable_size,
        approval,
        parts::{bar, error_text, message},
    },
    DataArrived, choose_file, redraw_while_running, render_progress, sizes,
};
use crate::{
    db::Server,
    guard::{Approval, Author, Change, Undo},
    runtime,
    transfer::run_script::{Script, ScriptProgress},
    undo::Outlook,
};

enum State {
    NoFile(Option<String>),
    Reading { progress: Arc<ScriptProgress>, size: u64, _task: Task<()>, _redraw: Task<()> },
    Ready(Box<Script>),
    Running { progress: Arc<ScriptProgress>, size: u64, statements: u64, _task: Task<()>, _redraw: Task<()> },
    Finished(u64),
}

pub struct ScriptView {
    server: Arc<Server>,
    name: String,
    state: State,
}

impl EventEmitter<DataArrived> for ScriptView {}

impl ScriptView {
    pub fn new(server: Arc<Server>) -> Self {
        Self { server, name: String::new(), state: State::NoFile(None) }
    }

    pub fn open_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if matches!(self.state, State::Running { .. }) {
            return;
        }
        self.name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let size = path.metadata().map_or(0, |metadata| metadata.len());
        let (engine, progress) = (self.server.engine(), Arc::new(ScriptProgress::default()));
        let reading = progress.clone();
        let read = runtime::spawn_blocking(cx, move || Script::read(&path, engine, &reading.file));
        let task = cx.spawn(async move |view, cx| {
            let read = read.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.state = match read {
                    Ok(script) => State::Ready(Box::new(script)),
                    Err(error) => State::NoFile(Some(format!("{error:#}"))),
                };
                cx.notify();
            });
        });
        let redraw = redraw_while_running(cx);
        self.state = State::Reading { progress, size, _task: task, _redraw: redraw };
        cx.notify();
    }

    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready(script) = &self.state else { return };
        let undo = if script.is_one_transaction() { Undo::RolledBack } else { Undo::Stays };
        let change = Change {
            statements: script.statements_to_approve(),
            rows: None,
            // More than one table can be behind it, so the name of the file is what gets typed.
            table: Some(self.name.clone()),
            undo,
            author: Author::Person,
            outlook: Outlook::lost(tr!("Swale cannot undo a whole file of statements.")),
            more: None,
        };
        let view = cx.weak_entity();
        approval::ask(change, &self.server, window, cx, move |approval, _, cx| {
            _ = view.update(cx, |view, cx| view.run(approval, cx));
        });
    }

    fn run(&mut self, approval: Approval, cx: &mut Context<Self>) {
        let State::Ready(script) = std::mem::replace(&mut self.state, State::NoFile(None)) else { return };
        let (size, statements) = (script.size, script.statements);
        let (server, progress) = (self.server.clone(), Arc::new(ScriptProgress::default()));
        let running = progress.clone();
        let ran = runtime::spawn(cx, async move { script.run(&server, approval, &running).await });
        let task = cx.spawn(async move |view, cx| {
            let ran = ran.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.state = match ran {
                    Ok(count) => State::Finished(count),
                    Err(error) => State::NoFile(Some(format!("{error:#}"))),
                };
                cx.emit(DataArrived);
                cx.notify();
            });
        });
        let redraw = redraw_while_running(cx);
        self.state = State::Running { progress, size, statements, _task: task, _redraw: redraw };
        cx.notify();
    }

    fn render_choose(&self, label: String, cx: &mut Context<Self>) -> Button {
        Button::new("choose-script").outline().small().label(label).on_click(cx.listener(
            |_, _, window, cx| choose_file(window, cx, |view, path, _, cx| view.open_file(path, cx)),
        ))
    }

    fn render_script(&self, script: &Script, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let header = bar(cx)
            .child(self.name.clone())
            .child(div().text_color(muted).child(readable_size(script.size)))
            .child(div().flex_1())
            .child(self.render_choose(tr!("Another file"), cx))
            .child(
                Button::new("review-script")
                    .primary()
                    .small()
                    .label(tr!("Review"))
                    .on_click(cx.listener(|view, _, window, cx| view.review(window, cx))),
            );
        let kinds = script.kinds.iter().map(|(kind, count)| {
            h_flex()
                .gap_3()
                .child(div().w(px(80.)).text_color(muted).child(count.to_string()))
                .child(kind.clone())
        });
        let consequence = match &script.runs_in_pieces {
            _ if script.is_one_transaction() => {
                tr!("It runs in one transaction. When a statement fails, nothing is changed.")
            }
            Some(reason) => {
                tr!(
                    "It cannot run in one transaction because of %{reason}. What ran before an error stays.",
                    reason
                )
            }
            None => tr!("What ran before an error stays."),
        };
        v_flex()
            .size_full()
            .child(header)
            .child(
                v_flex()
                    .id("script-kinds")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_3()
                    .text_sm()
                    .child(consequence)
                    .child(v_flex().gap_1().children(kinds)),
            )
            .into_any_element()
    }

    fn render_progress_of(
        &self,
        label: String,
        progress: &Arc<ScriptProgress>,
        size: u64,
        cx: &App,
    ) -> AnyElement {
        let read = progress.file.bytes_read.load(Ordering::Relaxed);
        let stopping = progress.clone();
        let label_of_stop = if progress.file.is_stopped() { tr!("Stopping") } else { tr!("Stop") };
        let stop = Button::new("stop-script").outline().small().label(label_of_stop);
        let stop = stop.on_click(move |_, _, _| stopping.file.stop());
        render_progress(format!("{label}, {}", sizes(read, size)), read, Some(size), stop, cx)
            .into_any_element()
    }
}

impl Render for ScriptView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.state {
            State::NoFile(error) => message(tr!("Run a file of SQL"), tr!("Drop a .sql file here."), cx)
                .children(error.clone().map(|error| error_text("script-error", error, cx)))
                .child(self.render_choose(tr!("Choose a file"), cx))
                .into_any_element(),
            State::Reading { progress, size, .. } => {
                self.render_progress_of(tr!("Reading the statements"), progress, *size, cx)
            }
            State::Ready(script) => self.render_script(script, cx),
            State::Running { progress, size, statements, .. } => {
                let done = progress.statements_run.load(Ordering::Relaxed);
                self.render_progress_of(
                    tr!("%{done} of %{statements} statements", done, statements),
                    progress,
                    *size,
                    cx,
                )
            }
            State::Finished(count) => message(tr!("%{count} statements ran", count), self.name.clone(), cx)
                .child(self.render_choose(tr!("Another file"), cx))
                .into_any_element(),
        };
        div()
            .id("script")
            .size_full()
            .on_drop(cx.listener(|view, dropped: &ExternalPaths, _, cx| {
                if let Some(path) = dropped.paths().first() {
                    view.open_file(path.clone(), cx);
                }
            }))
            .child(content)
    }
}
