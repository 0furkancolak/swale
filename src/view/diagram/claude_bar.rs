//! The line that asks Claude for a design. What comes back is only a proposal.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
        v_flex,
    },
    *,
};

use crate::{
    assistant::{self, AskError, Model},
    diagram::claude::{Proposal, propose},
    platform::SECRET_STORE,
    runtime,
    view::parts::{bar, error_text},
};

pub enum ClaudeEvent {
    /// The person pressed Enter on this request.
    Requested(String),
    Proposed(Proposal),
}

/// What Claude is told.
#[derive(Clone)]
pub struct Task {
    pub engine: String,
    pub text: String,
    pub request: String,
}

enum State {
    Idle,
    Asking {
        _task: gpui_kit::Task<()>,
    },
    /// The task waits until there is a key.
    NeedsKey {
        reason: String,
        task: Task,
    },
    Failed(String),
}

pub struct ClaudeBar {
    request: Entity<InputState>,
    key: Entity<InputState>,
    model: Model,
    state: State,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<ClaudeEvent> for ClaudeBar {}

impl ClaudeBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let request = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("Ask Claude for a design or a change to it"))
        });
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr!("Claude API key")));
        let subscriptions = [
            cx.subscribe(&request, |_, request, event, cx| {
                let text = request.read(cx).value().trim().to_owned();
                if let InputEvent::PressEnter { .. } = event
                    && !text.is_empty()
                {
                    cx.emit(ClaudeEvent::Requested(text));
                }
            }),
            cx.subscribe_in(&key, window, |bar, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    bar.save_key(window, cx);
                }
            }),
        ];
        Self { request, key, model: Model::load(), state: State::Idle, _subscriptions: subscriptions }
    }

    pub fn is_asking(&self) -> bool {
        matches!(self.state, State::Asking { .. })
    }

    pub fn clear_request(&self, window: &mut Window, cx: &mut App) {
        self.request.update(cx, |field, cx| field.set_value("", window, cx));
    }

    pub fn ask(&mut self, task: Task, cx: &mut Context<Self>) {
        let model = self.model;
        let answer = runtime::spawn_while_wanted(cx, {
            let task = task.clone();
            async move { Ok(answer(model, task).await) }
        });
        let waiting = cx.spawn(async move |bar, cx| {
            let answer = answer.await.unwrap_or_else(|error| Err(AskError::Failed(error)));
            _ = bar.update(cx, |bar, cx| {
                bar.state = match answer {
                    Ok(proposal) => {
                        cx.emit(ClaudeEvent::Proposed(proposal));
                        State::Idle
                    }
                    Err(AskError::NeedsKey(reason)) => State::NeedsKey { reason, task },
                    Err(AskError::Failed(error)) => State::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        });
        self.state = State::Asking { _task: waiting };
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.state = State::Idle;
        cx.notify();
    }

    fn save_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::NeedsKey { task, .. } = &self.state else { return };
        let task = task.clone();
        let key = self.key.read(cx).value().trim().to_owned();
        if key.is_empty() {
            return;
        }
        // The window keeps no copy of it.
        self.key.update(cx, |field, cx| field.set_value("", window, cx));
        let saved = runtime::spawn_blocking(cx, move || assistant::save_key(&key));
        let waiting = cx.spawn(async move |bar, cx| {
            let saved = saved.await;
            _ = bar.update(cx, |bar, cx| match saved {
                // The design may have changed meanwhile, so the person asks for it again.
                Ok(()) => cx.emit(ClaudeEvent::Requested(task.request)),
                Err(error) => {
                    bar.state = State::Failed(format!("{error:#}"));
                    cx.notify();
                }
            });
        });
        self.state = State::Asking { _task: waiting };
        cx.notify();
    }

    fn choose_model(&mut self, model: Model, window: &mut Window, cx: &mut Context<Self>) {
        self.model = model;
        if let Err(error) = model.save() {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        cx.notify();
    }

    fn render_model_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bar = cx.entity().downgrade();
        let current = self.model;
        Button::new("design-model").ghost().small().label(current.label()).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let menu = menu.label(tr!("Sees the design, never rows")).separator();
                Model::ALL.into_iter().fold(menu, |menu, model| {
                    let bar = bar.clone();
                    let item = PopupMenuItem::new(model.label()).checked(model == current);
                    menu.item(item.on_click(move |_, window, cx| {
                        _ = bar.update(cx, |bar, cx| bar.choose_model(model, window, cx));
                    }))
                })
            },
        )
    }

    fn render_answer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.state {
            State::Idle | State::Asking { .. } => None,
            State::Failed(error) => Some(error_text("design-error", error.clone(), cx).into_any_element()),
            State::NeedsKey { reason, .. } => {
                let save = Button::new("save-design-key")
                    .primary()
                    .small()
                    .label(tr!("Save key"))
                    .on_click(cx.listener(|bar, _, window, cx| bar.save_key(window, cx)));
                let field = Input::new(&self.key).id("claude-key").aria_label(tr!("Claude API key")).small();
                let note = tr!(
                    "%{reason} It is kept in the %{store}, and Anthropic bills its use. Claude sees this design, never rows.",
                    reason,
                    store = tr!(SECRET_STORE)
                );
                let form = v_flex()
                    .gap_2()
                    .child(div().text_sm().child(note))
                    .child(h_flex().gap_2().child(div().w(px(320.)).child(field)).child(save));
                Some(form.into_any_element())
            }
        }
    }
}

async fn answer(model: Model, task: Task) -> Result<Proposal, AskError> {
    let claude = tokio::task::spawn_blocking(assistant::claude)
        .await
        .map_err(|error| AskError::Failed(error.into()))??;
    propose(&claude, model, &task.engine, &task.text, &task.request).await
}

impl Render for ClaudeBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_asking = self.is_asking();
        let spinner = is_asking.then(|| Spinner::new().small());
        let request = Input::new(&self.request)
            .id("describe-design")
            .aria_label(tr!("Describe what you need"))
            .appearance(false)
            .px_0()
            .disabled(is_asking);
        let stop = is_asking.then(|| {
            let stop = Button::new("stop-claude").ghost().small().label(tr!("Stop"));
            stop.on_click(cx.listener(|bar, _, _, cx| bar.stop(cx)))
        });
        let answer = self
            .render_answer(cx)
            .map(|answer| div().p_3().border_b_1().border_color(cx.theme().border).child(answer));
        let strip = bar(cx)
            .children(spinner)
            .child(div().flex_1().min_w_0().child(request))
            .children(stop)
            .child(self.render_model_menu(cx));
        v_flex().flex_shrink_0().child(strip).children(answer)
    }
}
