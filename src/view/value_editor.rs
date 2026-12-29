//! A larger editor for values that do not fit in a cell: long texts, several lines, JSON.

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, InputEvent},
        label::Label,
    },
    *,
};

use super::format::indent_json;
use crate::picture::picture_in;

pub struct Content {
    pub name: SharedString,
    /// Whole, or None for NULL.
    pub value: Option<String>,
    pub accepts_null: bool,
}

/// `apply` gets the new value, None for NULL. It is not called when the person cancels.
pub fn open(
    content: Content,
    window: &mut Window,
    cx: &mut App,
    apply: impl Fn(Option<String>, &mut Window, &mut App) + 'static,
) {
    let Content { name, value, accepts_null } = content;
    let text = value.unwrap_or_default();
    let picture = picture_in(&text);
    let format = is_json(&text).then(|| {
        let indented = SharedString::from(indent_json(&text));
        (indented != text).then_some(indented)
    });
    let format = format.flatten();
    let editor = editor_of(text, window, cx);
    let apply = Rc::new(apply);
    let apply_text = Rc::new({
        let (editor, apply) = (editor.clone(), apply.clone());
        move |window: &mut Window, cx: &mut App| {
            let text = editor.read(cx).value().to_string();
            window.close_dialog(cx);
            apply(Some(text), window, cx);
        }
    });
    let submitted = window.subscribe(&editor, cx, {
        let apply_text = apply_text.clone();
        move |_, event, window, cx| {
            if let InputEvent::PressEnter { secondary: true, .. } = event {
                apply_text(window, cx);
            }
        }
    });
    let is_new = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        // Lives as long as the dialog.
        _ = &submitted;
        if is_new.replace(false) {
            editor.focus_handle(cx).focus(window, cx);
        }
        let set_null = accepts_null.then(|| {
            let apply = apply.clone();
            Button::new("value-null").ghost().small().label(tr!("Set to NULL")).on_click(
                move |_, window, cx| {
                    window.close_dialog(cx);
                    apply(None, window, cx);
                },
            )
        });
        let format = format.clone().map(|indented| {
            let editor = editor.clone();
            Button::new("value-format").ghost().small().label(tr!("Format")).on_click(move |_, window, cx| {
                editor.update(cx, |editor, cx| editor.set_value(indented.clone(), window, cx));
            })
        });
        let cancel = Button::new("value-cancel")
            .outline()
            .small()
            .label(tr!("Cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let apply_text = apply_text.clone();
        let apply_button = Button::new("value-apply")
            .primary()
            .small()
            .label(tr!("Apply"))
            .on_click(move |_, window, cx| apply_text(window, cx));
        // Below a picture the digits are only a side matter.
        let input_height = if picture.is_some() { px(80.) } else { px(380.) };
        let input = Editor::new(&editor)
            .aria_label(name.clone())
            .h(input_height)
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone());
        dialog
            .title(name.clone())
            .w(px(720.))
            // A click next to it would lose what was typed.
            .overlay_closable(false)
            .children(picture.clone().map(render_picture))
            .child(input)
            .child(
                h_flex()
                    .pt_2()
                    .gap_2()
                    .children(set_null)
                    .children(format)
                    .child(div().flex_1())
                    .child(cancel)
                    .child(apply_button),
            )
    });
}

/// How much of the value `show` was given.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Whole,
    Start,
}

/// For a value that cannot be changed here.
pub fn show(name: SharedString, text: String, shown: Shown, window: &mut Window, cx: &mut App) {
    let picture = picture_in(&text);
    let text = if is_json(&text) { indent_json(&text) } else { text };
    let editor = editor_of(text, window, cx);
    let is_new = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if is_new.replace(false) {
            editor.focus_handle(cx).focus(window, cx);
        }
        // Below a picture the digits are only a side matter.
        let input_height = if picture.is_some() { px(80.) } else { px(380.) };
        let input = Editor::new(&editor)
            .aria_label(name.clone())
            .readonly(true)
            .h(input_height)
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone());
        let hint = (shown == Shown::Start).then(|| {
            Label::new(tr!("Only the start is here. An export has the whole value."))
                .id("value-hint")
                .text_xs()
                .text_color(cx.theme().muted_foreground)
        });
        let picture = picture.clone().map(render_picture);
        dialog.title(name.clone()).w(px(720.)).children(picture).child(input).children(hint)
    });
}

fn render_picture(picture: Arc<Image>) -> impl IntoElement {
    img(picture).max_w_full().max_h(px(300.)).mb_2().object_fit(ObjectFit::ScaleDown)
}

pub fn is_json(text: &str) -> bool {
    text.trim_start().starts_with(['{', '[']) && serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// In its own colours when it is JSON.
pub fn editor_of(text: String, window: &mut Window, cx: &mut App) -> Entity<EditorState> {
    let is_json = is_json(&text);
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language(if is_json { "json" } else { "text" })
            .folding(false)
            .indent_guides(false)
            .soft_wrap(true)
            .default_value(text)
    })
}
