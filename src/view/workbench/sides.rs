//! The two buttons in the bar of a table: its rows, or how it is built.

use gpui_kit::{
    component::{
        Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
    *,
};

use super::{Side, Workbench};

/// Each of the two pages has its own, so it always knows which one it stands in.
pub struct SideSwitch {
    pub workbench: WeakEntity<Workbench>,
    pub shown: Side,
}

impl Render for SideSwitch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let choice = |id: &'static str, label: String, side: Side| {
            Button::new(id).ghost().small().label(label).selected(side == self.shown).on_click(cx.listener(
                move |switch, _, window, cx| {
                    _ = switch.workbench.update(cx, |workbench, cx| workbench.show_side(side, window, cx));
                },
            ))
        };
        h_flex().flex_shrink_0().gap_1().child(choice("show-data", tr!("Data"), Side::Data)).child(choice(
            "show-structure",
            tr!("Structure"),
            Side::Structure,
        ))
    }
}
