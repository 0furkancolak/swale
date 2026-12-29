//! Small pieces that more than one screen draws.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _, button::Button, h_flex,
        highlighter::SyntaxHighlighter, input::Rope, label::Label, v_flex,
    },
    *,
};

use super::sql_colors;
use crate::{connection_url, connections::ConnectionColor, db::Engine, theme, workbench::coloring};

/// Every strip above or below something. One height and one left edge for all of them, which the cells of the
/// grid share.
pub fn bar(cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .h_10()
        .pl_3()
        .pr_2()
        .gap_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_sm()
}

/// A statement in its colors.
pub fn sql(text: SharedString, cx: &App) -> StyledText {
    let theme = cx.theme().highlight_theme.clone();
    let everything = 0..text.len();
    // What MongoDB and Qdrant get.
    let colors = if text.trim_start().starts_with(['{', '[']) {
        let mut highlighter = SyntaxHighlighter::new("json");
        highlighter.update(None, &Rope::from_str(&text), None);
        highlighter.styles(&everything, &*theme)
    } else {
        // shortcut: quotes as PostgreSQL has them, so `\'` in a value of MySQL ends its color too early. Take the
        // engine as an argument if that is seen.
        sql_colors::styles(&coloring::kinds(&text, Engine::Postgres), &everything, &*theme)
    };
    StyledText::new(text).with_highlights(colors)
}

pub fn message(title: impl Into<SharedString>, detail: impl Into<SharedString>, cx: &App) -> Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_8()
        .child(div().font_medium().child(title.into()))
        .child(
            div()
                .max_w(px(480.))
                .text_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(detail.into()),
        )
}

/// Selectable, so what a server said can be copied.
pub fn error_text(id: &'static str, error: impl Into<SharedString>, cx: &App) -> Label {
    Label::new(error).id(id).selectable(true).text_sm().text_color(cx.theme().danger)
}

pub fn retry_button(on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Button {
    Button::new("retry").outline().small().label(tr!("Try again")).on_click(on_click)
}

/// The asset path of the logo of the database a URL leads to.
pub fn logo_of(url: &str) -> SharedString {
    connection_url::parse(url)
        .and_then(|pasted| pasted.url.product.logo())
        .unwrap_or_else(|| IconName::Database.path())
}

/// In the grey of the other icons.
pub fn render_logo(path: &SharedString, cx: &App) -> Svg {
    svg().path(path.clone()).flex_shrink_0().size_4().text_color(cx.theme().muted_foreground)
}

/// The color a person gave a connection.
pub fn color_dot(color: ConnectionColor) -> Div {
    div().flex_shrink_0().size_2().rounded_full().bg(theme::connection_color(color))
}
