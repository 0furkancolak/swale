//! The line above the editor that asks AI for a query.

use std::sync::Arc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        label::Label,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
        v_flex,
    },
    *,
};

use super::parts::{bar, error_text};
use crate::{
    assets::ASK,
    assistant::{self, AskError, Model, Question, Reach, Reply, program::Agent},
    db::Server,
    platform::SECRET_STORE,
    runtime,
    schema::read_schema,
};

/// The person pressed Enter on this request.
pub struct Requested(pub String);
/// Claude wrote this query.
pub struct Written(pub String);

enum State {
    Idle,
    Asking {
        _task: Task<()>,
    },
    Explained(String),
    /// The question waits until there is a key.
    NeedsKey {
        reason: String,
        question: Question,
    },
    Failed(String),
}

pub struct AskBar {
    server: Arc<Server>,
    request: Entity<InputState>,
    key: Entity<InputState>,
    reach: Reach,
    model: Model,
    state: State,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<Requested> for AskBar {}
impl EventEmitter<Written> for AskBar {}

impl AskBar {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let request = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("Ask AI to write, explain or fix a query"))
        });
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(tr!("Claude API key")));
        let subscriptions = [
            cx.subscribe(&request, |_, request, event, cx| {
                let text = request.read(cx).value().trim().to_owned();
                if let InputEvent::PressEnter { .. } = event
                    && !text.is_empty()
                {
                    cx.emit(Requested(text));
                }
            }),
            cx.subscribe_in(&key, window, |bar, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    bar.save_key(window, cx);
                }
            }),
        ];
        Self {
            server,
            request,
            key,
            reach: Reach::load(),
            model: Model::load(),
            state: State::Idle,
            _subscriptions: subscriptions,
        }
    }

    /// The settings can have changed since it was made.
    pub fn read_choices(&mut self, cx: &mut Context<Self>) {
        (self.reach, self.model) = (Reach::load(), Model::load());
        cx.notify();
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.request.focus_handle(cx)
    }

    pub fn set_request(&self, request: &str, window: &mut Window, cx: &mut App) {
        self.request.update(cx, |field, cx| field.set_value(request.to_owned(), window, cx));
    }

    pub fn ask(&mut self, question: Question, cx: &mut Context<Self>) {
        let (server, model) = (self.server.clone(), self.model);
        let answer = runtime::spawn_while_wanted(cx, {
            let question = question.clone();
            async move { Ok(answer(server, model, question).await) }
        });
        let task = cx.spawn(async move |bar, cx| {
            let answer = answer.await.unwrap_or_else(|error| Err(AskError::Failed(error)));
            _ = bar.update(cx, |bar, cx| bar.finish(question, answer, cx));
        });
        self.state = State::Asking { _task: task };
        cx.notify();
    }

    fn finish(&mut self, question: Question, answer: Result<Reply, AskError>, cx: &mut Context<Self>) {
        self.state = match answer {
            Ok(reply) => {
                if !reply.query.is_empty() {
                    cx.emit(Written(reply.query));
                }
                State::Explained(reply.explanation)
            }
            Err(AskError::NeedsKey(reason)) => State::NeedsKey { reason, question },
            Err(AskError::Failed(error)) => State::Failed(format!("{error:#}")),
        };
        cx.notify();
    }

    /// Also ends the program, or the request, that is at work.
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.state = State::Idle;
        cx.notify();
    }

    fn save_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::NeedsKey { question, .. } = &self.state else { return };
        let question = question.clone();
        let key = self.key.read(cx).value().trim().to_owned();
        if key.is_empty() {
            return;
        }
        // The window keeps no copy of it.
        self.key.update(cx, |field, cx| field.set_value("", window, cx));
        let saved = runtime::spawn_blocking(cx, move || assistant::save_key(&key));
        let task = cx.spawn(async move |bar, cx| {
            let saved = saved.await;
            _ = bar.update(cx, |bar, cx| match saved {
                Ok(()) => bar.ask(question, cx),
                Err(error) => {
                    bar.state = State::Failed(format!("{error:#}"));
                    cx.notify();
                }
            });
        });
        self.state = State::Asking { _task: task };
        cx.notify();
    }

    fn choose_model(&mut self, model: Model, window: &mut Window, cx: &mut Context<Self>) {
        self.model = model;
        if let Err(error) = model.save() {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        cx.notify();
    }

    fn choose_reach(&mut self, reach: Reach, window: &mut Window, cx: &mut Context<Self>) {
        self.reach = reach;
        if let Err(error) = reach.save() {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        cx.notify();
    }

    /// Who is asked. Codex and Cursor choose their model themselves.
    fn render_model_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bar = cx.entity().downgrade();
        let (chosen, current) = (self.reach, self.model);
        let label = match chosen {
            Reach::Program(agent @ (Agent::Codex | Agent::Cursor)) => agent.name(),
            Reach::Program(Agent::Claude) | Reach::ApiKey => current.label(),
        };
        Button::new("model").ghost().small().label(label).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let menu = Reach::ALL.iter().copied().fold(menu, |menu, reach| {
                    let bar = bar.clone();
                    let item = PopupMenuItem::new(reach.label()).checked(reach == chosen);
                    menu.item(item.on_click(move |_, window, cx| {
                        _ = bar.update(cx, |bar, cx| bar.choose_reach(reach, window, cx));
                    }))
                });
                if matches!(chosen, Reach::Program(Agent::Codex | Agent::Cursor)) {
                    return menu;
                }
                let menu = menu.separator();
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
            State::Explained(explanation) => {
                let text = Label::new(explanation.clone()).id("explanation").selectable(true).text_sm();
                Some(text.into_any_element())
            }
            State::Failed(error) => Some(error_text("ask-error", error.clone(), cx).into_any_element()),
            State::NeedsKey { reason, .. } => {
                let save = Button::new("save-key")
                    .primary()
                    .small()
                    .label(tr!("Save key"))
                    .on_click(cx.listener(|bar, _, window, cx| bar.save_key(window, cx)));
                let field = Input::new(&self.key).id("claude-key").aria_label(tr!("Claude API key")).small();
                let note = tr!(
                    "%{reason} It is kept in the %{store}, and Anthropic bills its use. Claude sees table and column names, the query and its error, never rows.",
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

async fn answer(server: Arc<Server>, model: Model, question: Question) -> Result<Reply, AskError> {
    let claude = tokio::task::spawn_blocking(assistant::claude)
        .await
        .map_err(|error| AskError::Failed(error.into()))??;
    // Read each time, so that a table made a minute ago is known.
    let schema = read_schema(&server).await.map_err(AskError::Failed)?;
    assistant::ask(&claude, model, server.engine(), &schema.describe(), &question).await
}

impl Render for AskBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let is_asking = matches!(self.state, State::Asking { .. });
        let icon = if is_asking {
            Spinner::new().small().into_any_element()
        } else {
            Icon::empty().path(ASK).small().text_color(muted).into_any_element()
        };
        let request = Input::new(&self.request)
            .id("ask-claude")
            .aria_label(tr!("Ask AI"))
            .appearance(false)
            .px_0()
            .disabled(is_asking);
        let stop = is_asking.then(|| {
            Button::new("stop-asking")
                .ghost()
                .small()
                .label(tr!("Stop"))
                .on_click(cx.listener(|bar, _, _, cx| bar.stop(cx)))
        });
        let answer = self
            .render_answer(cx)
            .map(|answer| div().p_3().border_b_1().border_color(cx.theme().border).child(answer));
        v_flex()
            .id("ask-bar")
            .flex_shrink_0()
            .child(
                bar(cx)
                    .child(icon)
                    .child(div().flex_1().min_w_0().child(request))
                    .children(stop)
                    .child(self.render_model_menu(cx)),
            )
            .children(answer)
    }
}
