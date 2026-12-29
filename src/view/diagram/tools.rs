//! What every diagram has in its strip: search, zoom and arrange.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        popover::Popover,
        v_flex,
    },
    *,
};

use super::canvas::Canvas;

pub struct Tools {
    canvas: Entity<Canvas>,
    /// Made with the first frame, because it needs the window.
    search: Option<(Entity<InputState>, Subscription)>,
    found: Option<usize>,
    _changed: Subscription,
}

impl Tools {
    pub fn new(canvas: Entity<Canvas>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&canvas, |_, _, cx| cx.notify());
        Self { canvas, search: None, found: None, _changed: changed }
    }

    pub fn canvas(&self) -> &Entity<Canvas> {
        &self.canvas
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let make = || {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Find a table or column")));
            let typed = cx.subscribe(&search, |tools: &mut Self, search, event, cx| match event {
                InputEvent::Change => {
                    let text = search.read(cx).value();
                    let found = tools.canvas.update(cx, |canvas, cx| canvas.find(&text, cx));
                    tools.found = (!text.trim().is_empty()).then_some(found);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => tools.canvas.update(cx, |canvas, cx| canvas.find_next(cx)),
                _ => {}
            });
            (search, typed)
        };
        self.search.get_or_insert_with(make).0.clone()
    }
}

impl Render for Tools {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let search = self.search(window, cx);
        let muted = cx.theme().muted_foreground;
        let search = Input::new(&search)
            .id("find-in-diagram")
            .aria_label(tr!("Find a table or column"))
            .small()
            .cleanable(true)
            .prefix(Icon::new(IconName::Search).small().text_color(muted));
        let found =
            self.found.map(|count| div().text_xs().text_color(muted).child(tr!("%{count} found", count)));
        let button = |id: &'static str, icon: IconName, name: String| {
            Button::new(id).ghost().small().icon(icon).tooltip(name.clone()).accessibility_label(name)
        };
        let zoom = format!("{:.0}%", self.canvas.read(cx).zoom() * 100.);
        h_flex()
            .gap_1()
            .child(div().w(px(220.)).child(search))
            .children(found)
            .child(div().flex_1())
            .child(button("arrange", IconName::LayoutGrid, tr!("Arrange all tables anew")).on_click(
                cx.listener(|tools, _, _, cx| tools.canvas.update(cx, |canvas, cx| canvas.arrange(cx))),
            ))
            .child(button("zoom-out", IconName::Minus, tr!("Zoom out")).on_click(cx.listener(
                |tools, _, _, cx| {
                    tools.canvas.update(cx, |canvas, cx| canvas.zoom_by(0.8, cx));
                },
            )))
            .child(div().w(px(36.)).text_xs().text_center().text_color(muted).child(zoom))
            .child(button("zoom-in", IconName::Plus, tr!("Zoom in")).on_click(cx.listener(
                |tools, _, _, cx| {
                    tools.canvas.update(cx, |canvas, cx| canvas.zoom_by(1.25, cx));
                },
            )))
            .child(button("fit", IconName::Maximize, tr!("Show all")).on_click(
                cx.listener(|tools, _, _, cx| tools.canvas.update(cx, |canvas, cx| canvas.fit(cx))),
            ))
    }
}

/// What is there and not drawn. None when everything is.
pub fn render_notices(notices: &[String], cx: &App) -> Option<impl IntoElement + use<>> {
    if notices.is_empty() {
        return None;
    }
    let count = notices.len();
    let label = if count == 1 { tr!("1 not shown") } else { tr!("%{count} not shown", count) };
    let trigger = Button::new("notices").ghost().small().label(label).text_color(cx.theme().muted_foreground);
    // More than this is no list that anybody reads.
    let lines: Vec<_> = notices.iter().take(200).cloned().map(|notice| div().child(notice)).collect();
    let list = v_flex().id("notice-list").gap_1().max_h(px(320.)).w(px(420.)).overflow_y_scroll().text_sm();
    Some(Popover::new("notices-popover").trigger(trigger).child(list.children(lines)))
}

/// The tools, with room for what a screen adds behind them.
pub fn tools_strip(tools: &Entity<Tools>) -> Div {
    h_flex().flex_1().min_w_0().gap_2().child(div().flex_1().min_w_0().child(tools.clone()))
}
