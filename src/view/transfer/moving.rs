//! Rows on their way into a table, and the decision about them at the end.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use anyhow::Result;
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
        approval,
        format::format_row_count,
        parts::{bar, error_text},
    },
    DataArrived, redraw_while_running, render_progress,
};
use crate::{
    db::Server,
    guard::{Approval, Author, Change, Undo},
    runtime,
    transfer::{
        self,
        copy::Source,
        file::{Inspection, Progress},
        load::{DECIDE_WITHIN_MINUTES, Load, MAX_REFUSED, Target},
    },
    undo::Outlook,
};

/// Where the rows come from.
#[derive(Clone)]
pub enum Input {
    /// The chosen columns of a file.
    File(Arc<Inspection>, Vec<usize>),
    Rows(Arc<Server>, Source),
}

#[derive(Default)]
struct Counts {
    accepted: AtomicU64,
    refused: AtomicU64,
}

enum State {
    Idle,
    Writing {
        progress: Arc<Progress>,
        counts: Arc<Counts>,
        total: Option<u64>,
        _task: Task<()>,
        _redraw: Task<()>,
    },
    /// The transaction is open and waits for the person.
    Deciding(Load),
    Finishing {
        _task: Task<()>,
    },
    Kept(u64),
    Undone,
    Failed(String),
}

pub struct Moving {
    state: State,
}

impl EventEmitter<DataArrived> for Moving {}

impl Moving {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Leaving without an answer keeps nothing.
        cx.on_release(|moving, cx| {
            if let State::Deciding(load) = std::mem::replace(&mut moving.state, State::Idle) {
                drop(runtime::spawn(cx, load.undo()));
            }
        })
        .detach();
        Self { state: State::Idle }
    }

    /// While this is true the form must not change what is being written.
    pub fn is_busy(&self) -> bool {
        matches!(self.state, State::Writing { .. } | State::Deciding(_) | State::Finishing { .. })
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.state, State::Idle)
    }

    /// Shows what will be written where, and starts when the person confirms.
    pub fn propose(
        &mut self,
        server: &Arc<Server>,
        target: Target,
        input: Input,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total = match &input {
            Input::File(file, _) => Some(file.records),
            Input::Rows(..) => None,
        };
        let statements = match target.statements(server.engine()) {
            Ok(statements) => statements,
            Err(error) => {
                self.state = State::Failed(format!("{error:#}"));
                return cx.notify();
            }
        };
        let change = Change {
            statements,
            // Refused rows are left to the person at the end, so no exact number is promised here.
            rows: None,
            table: Some(target.table.clone()),
            undo: Undo::RolledBack,
            author: Author::Person,
            outlook: Outlook::lost(tr!(
                "Swale cannot take rows of an import back once they are kept. Until then nothing is final."
            )),
            more: None,
        };
        let (moving, into) = (cx.weak_entity(), server.clone());
        approval::ask(change, server, window, cx, move |approval, _, cx| {
            _ = moving.update(cx, |moving, cx| moving.start(into, approval, target, input, total, cx));
        });
    }

    fn start(
        &mut self,
        server: Arc<Server>,
        approval: Approval,
        target: Target,
        input: Input,
        total: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let (progress, counts) = (Arc::new(Progress::default()), Arc::new(Counts::default()));
        let (stopping, counting) = (progress.clone(), counts.clone());
        let written = runtime::spawn(cx, async move {
            let on_written = move |load: &Load| {
                counting.accepted.store(load.accepted, Ordering::Relaxed);
                counting.refused.store(load.refused.len() as u64, Ordering::Relaxed);
            };
            let load = Load::begin(&server, approval, target).await?;
            match input {
                Input::File(file, chosen) => transfer::import(load, file, chosen, stopping, on_written).await,
                Input::Rows(from, source) => {
                    transfer::copy_rows(load, from, source, stopping, on_written).await
                }
            }
        });
        let task = cx.spawn(async move |moving, cx| {
            let written = written.await;
            _ = moving.update(cx, |moving: &mut Self, cx| {
                moving.state = match written {
                    Ok(load) => State::Deciding(load),
                    Err(error) => State::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        });
        let redraw = redraw_while_running(cx);
        self.state = State::Writing { progress, counts, total, _task: task, _redraw: redraw };
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let State::Writing { progress, .. } = &self.state {
            progress.stop();
        }
        cx.notify();
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        self.finish(cx, |load| async move { load.keep().await.map(State::Kept) });
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.finish(cx, |load| async move { load.undo().await.map(|()| State::Undone) });
    }

    fn finish<Work>(&mut self, cx: &mut Context<Self>, decide: impl FnOnce(Load) -> Work)
    where
        Work: Future<Output = Result<State>> + Send + 'static,
    {
        let State::Deciding(load) = std::mem::replace(&mut self.state, State::Idle) else { return };
        let decided = runtime::spawn(cx, decide(load));
        let task = cx.spawn(async move |moving, cx| {
            let decided = decided.await;
            _ = moving.update(cx, |moving: &mut Self, cx| {
                moving.state = decided.unwrap_or_else(|error| State::Failed(format!("{error:#}")));
                cx.emit(DataArrived);
                cx.notify();
            });
        });
        self.state = State::Finishing { _task: task };
        cx.notify();
    }

    pub fn start_over(&mut self, cx: &mut Context<Self>) {
        if !self.is_busy() {
            self.state = State::Idle;
            cx.notify();
        }
    }

    fn render_writing(
        &self,
        progress: &Progress,
        counts: &Counts,
        total: Option<u64>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accepted = counts.accepted.load(Ordering::Relaxed);
        let refused = counts.refused.load(Ordering::Relaxed);
        let mut label = match total {
            Some(total) => {
                tr!("%{accepted} of %{one}", accepted, one = format_row_count(total as usize, false, None))
            }
            None => format_row_count(accepted as usize, false, None),
        };
        if refused > 0 {
            label += &tr!(", %{refused} refused", refused);
        }
        let stop = Button::new("stop-moving")
            .outline()
            .small()
            .label(if progress.is_stopped() { tr!("Stopping") } else { tr!("Stop") })
            .on_click(cx.listener(|moving, _, _, cx| moving.stop(cx)));
        render_progress(label, accepted + refused, total, stop, cx).into_any_element()
    }

    fn render_decision(&self, load: &Load, cx: &mut Context<Self>) -> AnyElement {
        let accepted = format_row_count(load.accepted as usize, false, None);
        let refused = load.refused.len();
        let summary = match refused {
            0 => tr!("%{accepted} written, not kept yet", accepted),
            _ => tr!("%{accepted} written, not kept yet. %{refused} refused", accepted, refused),
        };
        let header = bar(cx)
            .child(div().flex_1().child(summary))
            .child(
                Button::new("undo-rows")
                    .outline()
                    .small()
                    .label(tr!("Undo"))
                    .on_click(cx.listener(|moving, _, _, cx| moving.undo(cx))),
            )
            .child(
                Button::new("keep-rows")
                    .primary()
                    .small()
                    .label(tr!("Keep %{accepted}", accepted))
                    .on_click(cx.listener(|moving, _, _, cx| moving.keep(cx))),
            );
        let muted = cx.theme().muted_foreground;
        let note = tr!(
            "The server undoes it by itself after %{minutes} minutes without an answer.",
            minutes = DECIDE_WITHIN_MINUTES
        );
        let list = load.refused.iter().map(|row| {
            h_flex()
                .gap_3()
                .py_0p5()
                .items_start()
                .child(
                    div()
                        .w(px(80.))
                        .flex_shrink_0()
                        .text_color(muted)
                        .child(tr!("Line %{line}", line = row.line)),
                )
                .child(div().flex_1().min_w_0().child(row.reason.clone()))
        });
        let text = load.refused.iter().map(|row| format!("{}\t{}", row.line, row.reason));
        let text = text.collect::<Vec<_>>().join("\n");
        let copy = (refused > 0).then(|| {
            Button::new("copy-refused")
                .ghost()
                .small()
                .label(tr!("Copy the refused rows"))
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
        });
        v_flex()
            .size_full()
            .child(header)
            .child(h_flex().px_3().py_2().gap_2().text_sm().text_color(muted).child(note).children(copy))
            .child(
                div()
                    .id("refused-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .text_sm()
                    // At most MAX_REFUSED, because more than that ends the import.
                    .children(list.take(MAX_REFUSED)),
            )
            .into_any_element()
    }

    fn render_end(&self, text: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let again = Button::new("start-over")
            .outline()
            .small()
            .label(tr!("Back"))
            .on_click(cx.listener(|moving, _, _, cx| moving.start_over(cx)));
        v_flex().p_3().gap_3().text_sm().child(text).child(h_flex().child(again)).into_any_element()
    }
}

impl Render for Moving {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.state {
            State::Idle => div().into_any_element(),
            State::Writing { progress, counts, total, .. } => {
                self.render_writing(progress, counts, *total, cx)
            }
            State::Deciding(load) => self.render_decision(load, cx),
            State::Finishing { .. } => div().p_3().text_sm().child(tr!("Finishing")).into_any_element(),
            State::Kept(rows) => {
                let text = tr!("%{one} kept", one = format_row_count(*rows as usize, false, None));
                self.render_end(text.into_any_element(), cx)
            }
            State::Undone => self.render_end(tr!("Nothing was kept").into_any_element(), cx),
            State::Failed(error) => {
                let error = error_text("moving-error", error.clone(), cx).into_any_element();
                self.render_end(error, cx)
            }
        }
    }
}
