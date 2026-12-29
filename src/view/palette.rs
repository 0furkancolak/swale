//! Quick search, on Cmd+K: a field over everything that can be opened from here.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        command::{Command, CommandItem, CommandState},
        h_flex,
    },
    *,
};

use crate::find::find;

actions!(swale, [OpenPalette]);

/// Something to choose. `T` says what it is to whoever opened the palette.
pub struct Choice<T> {
    pub icon: IconName,
    pub name: SharedString,
    /// Where it is, such as its schema.
    pub detail: SharedString,
    pub value: T,
}

type OnChoose<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

/// Makes the last choice out of the typed text, such as searching it in the open table.
type ChoiceForText<T> = Box<dyn Fn(&str) -> Option<Choice<T>>>;

pub struct Palette<T> {
    choices: Vec<Choice<T>>,
    choice_for_text: ChoiceForText<T>,
    state: Entity<CommandState>,
    on_choose: OnChoose<T>,
}

/// Opens over the window. It closes when something is chosen, and with Escape.
pub fn open_palette<T: Clone + 'static>(
    choices: Vec<Choice<T>>,
    choice_for_text: impl Fn(&str) -> Option<Choice<T>> + 'static,
    on_choose: impl Fn(T, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Palette<T>> {
    let palette = cx.new(|cx| Palette {
        choices,
        choice_for_text: Box::new(choice_for_text),
        state: cx.new(|cx| CommandState::new(window, cx)),
        on_choose: Rc::new(on_choose),
    });
    let opened = palette.clone();
    let needs_focus = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if needs_focus.replace(false) {
            palette.read(cx).state.clone().update(cx, |state, cx| state.focus(window, cx));
        }
        dialog.w(px(560.)).p_0().close_button(false).child(palette.clone())
    });
    opened
}

impl<T: 'static> Palette<T> {
    /// For what is found while the palette is open already.
    pub fn add(&mut self, choices: Vec<Choice<T>>, cx: &mut Context<Self>) {
        self.choices.extend(choices);
        cx.notify();
    }
}

impl<T: Clone + 'static> Render for Palette<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.state.read(cx).query(cx);
        let found = find(self.choices.iter().map(|choice| choice.name.as_ref()), &text);
        let made_from_text =
            Some(text.trim()).filter(|text| !text.is_empty()).and_then(|text| (self.choice_for_text)(text));

        let mut items = Vec::new();
        let mut values = Vec::new();
        for choice in found.into_iter().map(|position| &self.choices[position]).chain(&made_from_text) {
            items.push(item(choice));
            values.push(choice.value.clone());
        }
        let on_choose = self.on_choose.clone();
        Command::new(&self.state)
            .bordered(false)
            .placeholder(tr!("Search"))
            // The order here is by how close a name is, which the component does not know.
            .filterable(false)
            .items(items)
            .max_h(px(380.))
            .empty(|_, _, cx| {
                div().p_4().text_sm().text_color(cx.theme().muted_foreground).child(tr!("Nothing found"))
            })
            .on_query(cx.listener(|_, _: &str, _, cx| cx.notify()))
            .on_confirm(move |chosen, window, cx| {
                let Some(value) = values.get(chosen.row).cloned() else { return };
                window.close_dialog(cx);
                on_choose(value, window, cx);
            })
    }
}

fn item<T>(choice: &Choice<T>) -> CommandItem {
    let Choice { icon, name, detail, .. } = choice;
    let (icon, name, detail) = (icon.clone(), name.clone(), detail.clone());
    CommandItem::new().label(name.clone()).child(move |_, cx| {
        let muted = cx.theme().muted_foreground;
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .text_sm()
            .child(Icon::new(icon.clone()).small().text_color(muted))
            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
            .child(div().flex_shrink_0().text_xs().text_color(muted).child(detail.clone()))
    })
}
