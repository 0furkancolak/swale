//! The list "Running on this Mac": what `discovery` found, and which of it is saved already.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::connect_form::product_icon;
use crate::{
    connections::Connection,
    discovery::{self, Found},
    platform::THIS_COMPUTER,
    runtime,
};

/// Above a form, higher lists scroll, so the form stays on screen. Ends within a row, which shows that there is more.
const MAX_HEIGHT: Pixels = px(240.);

/// What the person clicked.
pub enum Chosen {
    New(Found),
    Saved(Connection),
}

pub struct LocalDatabases {
    saved: Vec<Connection>,
    found: Vec<Found>,
    max_height: Option<Pixels>,
    _looking: Task<()>,
}

impl EventEmitter<Chosen> for LocalDatabases {}

impl LocalDatabases {
    pub fn new(saved: Vec<Connection>, cx: &mut Context<Self>) -> Self {
        let mut list =
            Self { saved, found: Vec::new(), max_height: Some(MAX_HEIGHT), _looking: Task::ready(()) };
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

    fn render_row(&self, index: usize, found: &Found, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let saved = found.saved_in(&self.saved).cloned();
        let note = match &saved {
            Some(_) => Some("Saved"),
            None => found.is_tunnel.then_some("Through a tunnel"),
        };
        let name = saved.as_ref().map_or(&found.name, |connection| &connection.name).clone();
        let action = if saved.is_some() { "Open" } else { "Fill in" };
        let label = format!("{action} {name}, {}, {}", found.product_label(), found.address());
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
            .children(note.map(|note| small(note.to_owned())))
            .child(small(found.address()));
        Button::new(("local-database", index))
            .ghost()
            .w_full()
            .h(px(28.))
            .px_2()
            .accessibility_label(label)
            .child(content)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(match &saved {
                    Some(connection) => Chosen::Saved(connection.clone()),
                    None => Chosen::New(chosen.clone()),
                });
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
            .tooltip("Look again")
            .on_click(cx.listener(|list, _, _, cx| list.look(cx)));
        let heading = h_flex()
            .justify_between()
            .child(div().text_sm().font_medium().child(format!("Running on {THIS_COMPUTER}")))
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
