//! The list "Running on this Mac": what `discovery` found, and which of it is saved already. A click logs in.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        spinner::Spinner,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::connect_form::product_icon;
use crate::{
    connections::Connection,
    discovery::{self, Found, login},
    platform::THIS_COMPUTER,
    runtime,
};

/// Above a form, higher lists scroll, so the form stays on screen. Ends within a row, which shows that there is more.
const MAX_HEIGHT: Pixels = px(240.);

/// What became of a click.
pub enum Chosen {
    Saved(Connection),
    /// It is not in the list of connections yet. Its password is in the keychain.
    LoggedIn(Connection),
    /// Only the person can go on.
    Unopened {
        found: Found,
        /// None when nothing was tried.
        reason: Option<String>,
    },
}

pub struct LocalDatabases {
    saved: Vec<Connection>,
    found: Vec<Found>,
    max_height: Option<Pixels>,
    _looking: Task<()>,
    logging_in: Option<LoggingIn>,
}

/// Dropping it stops the attempt.
struct LoggingIn {
    port: u16,
    _task: Task<()>,
}

impl EventEmitter<Chosen> for LocalDatabases {}

impl LocalDatabases {
    pub fn new(saved: Vec<Connection>, cx: &mut Context<Self>) -> Self {
        let mut list = Self {
            saved,
            found: Vec::new(),
            max_height: Some(MAX_HEIGHT),
            _looking: Task::ready(()),
            logging_in: None,
        };
        list.look(cx);
        list
    }

    /// For a page that scrolls by itself.
    pub fn shows_all(mut self) -> Self {
        self.max_height = None;
        self
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let found = runtime::spawn(cx, async { Ok(discovery::find().await) });
        self._looking = cx.spawn(async move |list, cx| {
            let Ok(found) = found.await else { return };
            _ = list.update(cx, |list, cx| {
                list.found = found;
                cx.notify();
            });
        });
    }

    fn open(&mut self, found: &Found, cx: &mut Context<Self>) {
        let found = found.clone();
        // The database is somewhere else, so nothing is tried there.
        if found.is_tunnel {
            cx.emit(Chosen::Unopened { found, reason: None });
            return;
        }
        let port = found.port;
        let logged_in = runtime::spawn_while_wanted(cx, login::log_in(found.clone()));
        let task = cx.spawn(async move |list, cx| {
            let chosen = match logged_in.await {
                Ok(connection) => Chosen::LoggedIn(connection),
                Err(error) => Chosen::Unopened { found, reason: Some(format!("{error:#}")) },
            };
            _ = list.update(cx, |list, cx| {
                list.logging_in = None;
                cx.emit(chosen);
                cx.notify();
            });
        });
        self.logging_in = Some(LoggingIn { port, _task: task });
        cx.notify();
    }

    fn render_row(&self, index: usize, found: &Found, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let saved = found.saved_in(&self.saved).cloned();
        let is_logging_in = self.logging_in.as_ref().is_some_and(|attempt| attempt.port == found.port);
        let note = match &saved {
            _ if is_logging_in => Some(tr!("Logging in")),
            Some(_) => Some(tr!("Saved")),
            None => found.is_tunnel.then_some(tr!("Through a tunnel")),
        };
        let name = saved.as_ref().map_or(&found.name, |connection| &connection.name).clone();
        let action = match &saved {
            _ if is_logging_in => tr!("Logging in to %{name}", name),
            None if found.is_tunnel => tr!("Fill in %{name}", name),
            _ => tr!("Open %{connection}", connection = name),
        };
        let label = format!("{action}, {}, {}", found.product_label(), found.address());
        let chosen = found.clone();
        let small = |text: String| div().flex_none().text_xs().text_color(muted).child(text);
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(product_icon(found.product).small())
            .child(div().min_w_0().truncate().text_sm().child(name))
            .child(small(found.product_label()))
            .child(div().flex_1())
            .children(is_logging_in.then(|| Spinner::new().xsmall()))
            .children(note.map(|note| small(note.to_owned())))
            .child(small(found.address()));
        Button::new(("local-database", index))
            .ghost()
            .w_full()
            .h(px(28.))
            .px_2()
            .accessibility_label(label)
            .disabled(self.logging_in.is_some())
            .child(content)
            .on_click(cx.listener(move |list, _, _, cx| match &saved {
                Some(connection) => cx.emit(Chosen::Saved(connection.clone())),
                None => list.open(&chosen, cx),
            }))
    }
}

impl Render for LocalDatabases {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        if self.found.is_empty() {
            return div();
        }
        let again = Button::new("look-again")
            .ghost()
            .xsmall()
            .icon(IconName::RefreshCw)
            .tooltip(tr!("Look again"))
            .on_click(cx.listener(|list, _, _, cx| list.look(cx)));
        let heading = h_flex()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .font_medium()
                    .child(tr!("Running on %{computer}", computer = tr!(THIS_COMPUTER))),
            )
            .child(again);
        let mut rows = v_flex()
            .id("local-databases")
            .overflow_y_scroll()
            .when_some(self.max_height, |this, height| this.max_h(height));
        let mut last_project = None;
        for (index, found) in self.found.iter().enumerate() {
            if let Some(project) = &found.project
                && last_project != Some(project)
            {
                rows = rows.child(div().px_2().pt_1().text_xs().text_color(muted).child(project.clone()));
            }
            last_project = found.project.as_ref();
            rows = rows.child(self.render_row(index, found, cx));
        }
        v_flex().gap_1().child(heading).child(rows)
    }
}
