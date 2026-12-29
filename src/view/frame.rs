//! How the window is divided: the sidebar and the row of tabs lie on the window colour, and the page is one sheet
//! on top. There is no bar across the window, so both rows at the top move it.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    base::h_resizable,
    component::{
        ActiveTheme as _, Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::resizable_panel,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::keys::ToggleTree;
use crate::theme;

/// The space for the window buttons, and the row of tabs beside it.
const TOP_ROW: f32 = 44.;

/// Where the buttons that close and hide the window end.
const WINDOW_BUTTONS: f32 = 80.;

/// A Mac draws its buttons over the sidebar, except in full screen.
fn buttons_lie_on_window(window: &Window) -> bool {
    cfg!(target_os = "macos") && !window.is_fullscreen()
}

/// Windows draws its buttons at the end of the tabs, and so does a Linux desktop that leaves the frame to its apps.
fn buttons_lie_beside_tabs(window: &Window) -> bool {
    cfg!(windows)
        || cfg!(target_os = "linux") && matches!(window.window_decorations(), Decorations::Client { .. })
}

/// Without a sidebar, the button that brings it back stands before the tabs.
pub fn frame(
    sidebar: Option<AnyElement>,
    tabs: Option<AnyElement>,
    page: AnyElement,
    window: &Window,
    cx: &App,
) -> Div {
    let is_hidden = sidebar.is_none();
    let before_tabs = match (is_hidden, buttons_lie_on_window(window)) {
        (true, true) => WINDOW_BUTTONS,
        _ => 0.,
    };
    // Other systems draw their window buttons in this row.
    let has_top_row = is_hidden || tabs.is_some() || !cfg!(target_os = "macos");
    let in_row = h_flex().size_full().gap_1().when(is_hidden, |this| this.child(toggle())).children(tabs);
    // The title bar never gets narrower than what is in it. Out of its layout, many tabs scroll instead of pushing
    // the buttons after them out of the window.
    let in_row = div().relative().flex_1().h_full().child(div().absolute().inset_0().child(in_row));
    let top_row = TitleBar::new().h(px(TOP_ROW)).border_b_0().pl(px(before_tabs)).child(in_row);
    let sheet = div()
        .flex_1()
        .min_h_0()
        .bg(theme::well())
        .border_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
        .child(page);
    let right = v_flex()
        .size_full()
        .pr_2()
        .pb_2()
        .when(is_hidden, |this| this.pl_2())
        .map(|this| match has_top_row {
            true => {
                let row = div().id("tab-row").flex_shrink_0().child(top_row);
                // Window buttons in this row reach the corner of the window.
                this.child(row.when(buttons_lie_beside_tabs(window), |row| row.mr(px(-8.))))
            }
            false => this.pt_2(),
        })
        .child(sheet);
    let sidebar = sidebar.map(|sidebar| {
        resizable_panel().fixed().size(px(256.)).size_range(px(200.)..px(400.)).child(sidebar)
    });
    let panes = h_resizable("panes")
        // The sheet has a border of its own, so nothing is drawn between the two.
        .with_handle_appearance(Rc::new(|_, _, _| Some(div().into_any_element())))
        .children(sidebar)
        .child(resizable_panel().child(right));
    div().size_full().child(panes)
}

/// Keeps the top of the sidebar free for the window buttons, where there are any. It moves the window.
pub fn window_buttons_space(window: &Window) -> Div {
    match buttons_lie_on_window(window) {
        true => {
            let row = TitleBar::new().window_controls(false).h(px(TOP_ROW)).border_b_0();
            div().flex_shrink_0().child(row)
        }
        false => div().flex_shrink_0().h_2(),
    }
}

/// In full screen the search takes the place of the window buttons, in line with the tabs.
pub fn search_on_top(search: impl IntoElement) -> Div {
    h_flex().flex_shrink_0().w_full().h(px(TOP_ROW)).child(div().flex_1().min_w_0().child(search))
}

/// Hides the sidebar, or brings it back.
pub fn toggle() -> Button {
    Button::new("toggle-sidebar")
        .ghost()
        .small()
        .icon(IconName::PanelLeft)
        .tooltip_with_action(tr!("Show or hide the sidebar"), &ToggleTree, None)
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleTree), cx))
}
