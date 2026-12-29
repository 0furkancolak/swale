//! In the settings: who is asked and how, whether that works, and what belongs to it.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::Button,
        h_flex,
        label::Label,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
        v_flex,
    },
    *,
};

use crate::{
    assistant::{self, Reach, program::Agent},
    runtime,
};

pub struct ClaudeReach {
    chosen: Reach,
    state: State,
    has_key: bool,
    _checking: Task<()>,
}

enum State {
    Checking,
    Works,
    Problem(String),
}

impl ClaudeReach {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut reach = Self {
            chosen: Reach::load(),
            state: State::Checking,
            has_key: false,
            _checking: Task::ready(()),
        };
        reach.check(cx);
        reach
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let chosen = self.chosen;
        self.state = State::Checking;
        let problem = runtime::spawn(cx, async move { Ok(chosen.problem().await) });
        // The keychain may ask the person first.
        let has_key = runtime::spawn_blocking(cx, assistant::has_key);
        self._checking = cx.spawn(async move |reach, cx| {
            let state = match problem.await {
                Ok(None) => State::Works,
                Ok(Some(problem)) => State::Problem(problem),
                Err(error) => State::Problem(format!("{error:#}")),
            };
            // What went wrong with the keychain is already said by the check of the key.
            let has_key = has_key.await.unwrap_or(false);
            _ = reach.update(cx, |reach, cx| {
                (reach.state, reach.has_key) = (state, has_key);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn after(&mut self, done: anyhow::Result<()>, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = done {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        self.chosen = Reach::load();
        self.check(cx);
    }

    fn choose_program(&mut self, agent: Agent, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
        let chosen = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |reach, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await
                && let Some(path) = paths.first()
            {
                _ = reach.update_in(cx, |reach, window, cx| reach.after(agent.choose(path), window, cx));
            }
        })
        .detach();
    }

    fn remove_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let removed = runtime::spawn_blocking(cx, assistant::remove_key);
        cx.spawn_in(window, async move |reach, cx| {
            let removed = removed.await;
            _ = reach.update_in(cx, |reach, window, cx| reach.after(removed, window, cx));
        })
        .detach();
    }

    fn reach_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (chosen, view) = (self.chosen, cx.entity());
        let button = Button::new("claude-reach").outline().small().label(chosen.label()).dropdown_caret(true);
        button.dropdown_menu(move |menu, _, _| {
            Reach::ALL.iter().copied().fold(menu, |menu, reach| {
                let view = view.clone();
                let item = PopupMenuItem::new(reach.label()).checked(reach == chosen);
                menu.item(item.on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| view.after(reach.save(), window, cx));
                }))
            })
        })
    }
}

impl Render for ClaudeReach {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let row = |name: String| {
            h_flex()
                .min_h_11()
                .justify_between()
                .gap_3()
                .border_b_1()
                .border_color(border)
                .text_sm()
                .child(name)
        };
        let muted = cx.theme().muted_foreground;
        let state = match &self.state {
            State::Checking => Spinner::new().small().into_any_element(),
            State::Works => Label::new(tr!("Ready")).text_color(muted).into_any_element(),
            State::Problem(problem) => {
                let problem = Label::new(problem.clone()).id("claude-problem").selectable(true);
                div().min_w_0().flex_1().py_2().child(problem).into_any_element()
            }
        };
        let agent = match self.chosen {
            Reach::Program(agent) => Some(agent),
            Reach::ApiKey => None,
        };
        let program = agent.map(|agent| {
            let path = agent.path().map_or_else(|| tr!("None found"), |path| path.display().to_string());
            let choose =
                Button::new("choose-claude").outline().small().label(tr!("Choose file…")).on_click(
                    cx.listener(move |reach, _, window, cx| reach.choose_program(agent, window, cx)),
                );
            let path = Label::new(path).text_color(muted).flex_1().min_w_0().truncate();
            row(tr!("Program")).child(path).child(choose)
        });
        // Also while the program is used, so a key that is no longer needed does not stay behind.
        let key = self.has_key.then(|| {
            let remove = Button::new("remove-claude-key")
                .outline()
                .small()
                .label(tr!("Remove"))
                .on_click(cx.listener(|reach, _, window, cx| reach.remove_key(window, cx)));
            row(if cfg!(windows) {
                tr!("API key in the Credential Manager")
            } else {
                tr!("API key in the keychain")
            })
            .child(remove)
        });
        v_flex()
            .child(row(tr!("Ask")).child(self.reach_menu(cx)))
            .child(row(tr!("State")).child(state))
            .children(program)
            .children(key)
    }
}
