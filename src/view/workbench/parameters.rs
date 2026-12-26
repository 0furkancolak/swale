//! A field for each parameter of the query, such as `:customer_id`.

use std::collections::HashMap;

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, h_flex,
        input::{Input, InputEvent, InputState},
    },
    *,
};

/// The person pressed Enter in one of the fields.
pub struct Filled;

#[derive(Default)]
pub struct Parameters {
    /// In the order of the text.
    names: Vec<String>,
    /// Also of names that are gone from the text, so a value survives while its name is typed again.
    fields: HashMap<String, (Entity<InputState>, Subscription)>,
}

impl EventEmitter<Filled> for Parameters {}

impl Parameters {
    pub fn set_names(&mut self, names: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if names == self.names {
            return;
        }
        for name in &names {
            if !self.fields.contains_key(name) {
                let field = cx.new(|cx| InputState::new(window, cx).placeholder("NULL"));
                let entered = cx.subscribe(&field, |_, _, event, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        cx.emit(Filled);
                    }
                });
                self.fields.insert(name.clone(), (field, entered));
            }
        }
        self.names = names;
        cx.notify();
    }

    /// An empty field is NULL, as its placeholder says.
    pub fn values(&self, names: &[String], cx: &App) -> Vec<Option<String>> {
        let value = |name: &String| {
            let (field, _) = self.fields.get(name)?;
            Some(field.read(cx).value().to_string()).filter(|value| !value.is_empty())
        };
        names.iter().map(value).collect()
    }

    /// Whether someone still has to look at these fields: the first time a query with them runs, all are empty.
    pub fn focus_first_if_all_empty(&self, names: &[String], window: &mut Window, cx: &mut App) -> bool {
        let is_all_empty = !names.is_empty() && self.values(names, cx).iter().all(Option::is_none);
        let first = names.first().and_then(|name| self.fields.get(name));
        if let Some((field, _)) = first.filter(|_| is_all_empty) {
            let focus = field.focus_handle(cx);
            // Enter in an empty field then means NULL.
            if !focus.is_focused(window) {
                focus.focus(window, cx);
                return true;
            }
        }
        false
    }
}

impl Render for Parameters {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields: Vec<_> = self
            .names
            .iter()
            .filter_map(|name| {
                let (field, _) = self.fields.get(name)?;
                let input = Input::new(field)
                    .id(SharedString::from(format!("parameter-{name}")))
                    .aria_label(name.clone())
                    .small()
                    .font_family(cx.theme().mono_font_family.clone());
                let label = div().text_xs().text_color(cx.theme().muted_foreground).child(name.clone());
                Some(h_flex().gap_2().child(label).child(div().w(px(160.)).child(input)))
            })
            .collect();
        if fields.is_empty() {
            return div();
        }
        h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .px_3()
            .py_1p5()
            .gap_x_4()
            .gap_y_1p5()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(fields)
    }
}
