//! The filter above the rows: one line of text, with a list of what can come next.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Enter, IndentInline, InputEvent, MoveDown, MoveUp},
    },
    *,
};

use super::{completion::FilterCompletion, sql_colors::color_sql};
use crate::{db::Engine, filter::suggest::KnownColumn};

/// The rows have to follow the text now.
pub struct FilterSubmitted;

pub struct FilterField {
    engine: Engine,
    text: Entity<EditorState>,
    /// The person went through the list or pressed Tab, so Enter means the marked suggestion.
    is_choosing: bool,
    _changed: Subscription,
}

impl EventEmitter<FilterSubmitted> for FilterField {}

impl FilterField {
    pub fn new(engine: Engine, text: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let example = engine.filter_example();
        let example = match engine {
            Engine::Redis => tr!("Find keys, such as %{example}", example),
            Engine::Elasticsearch => tr!("Search, such as %{example}", example),
            _ => tr!("Filter, such as %{example}", example),
        };
        // The list of suggestions belongs to the kit's editor, so this is one with a single line.
        let text = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language(if engine.speaks_sql() { "sql" } else { "text" })
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(false)
                .auto_close(false)
                .searchable(false)
                .scroll_beyond_last_line(None)
                .placeholder(example)
                .default_value(text);
            editor.set_submit_on_enter(true, cx);
            color_sql(&mut editor, engine, cx);
            editor
        });
        let changed = cx.subscribe_in(&text, window, |field, _, event, window, cx| match event {
            // While the list is open, it takes this key and nothing arrives here.
            InputEvent::PressEnter { .. } => cx.emit(FilterSubmitted),
            InputEvent::Change => field.on_change(window, cx),
            _ => {}
        });
        Self { engine, text, is_choosing: false, _changed: changed }
    }

    pub fn set_columns(&mut self, columns: Vec<KnownColumn>, cx: &mut Context<Self>) {
        let completion = FilterCompletion { engine: self.engine, columns };
        self.text.update(cx, |text, _| text.lsp_mut().completion_provider = Some(Rc::new(completion)));
    }

    pub fn text(&self, cx: &App) -> String {
        self.text.read(cx).value().trim().to_owned()
    }

    pub fn set_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.text.update(cx, |field, cx| field.set_value(text, window, cx));
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.text.focus_handle(cx).focus(window, cx);
    }

    fn on_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_choosing = false;
        let text = self.text.read(cx).value();
        if text.contains('\n') {
            // Pasted. The other lines would be out of sight.
            let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            self.set_text(one_line, window, cx);
        } else if text.trim().is_empty() {
            // Clearing the field shows every row again without another key.
            cx.emit(FilterSubmitted);
        }
        cx.notify();
    }

    /// Takes the choice, as Enter does. Without a list it goes to the next field.
    fn on_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.text.read(cx).completion_menu_state().open {
            self.is_choosing = true;
            window.dispatch_action(Box::new(Enter { secondary: false, shift: false }), cx);
        } else {
            window.focus_next(cx);
        }
    }

    fn go_through_list(&mut self, cx: &mut Context<Self>) {
        self.is_choosing = self.text.read(cx).completion_menu_state().open;
    }

    /// The list always marks its first suggestion. Enter only takes it when a word is half typed or the person chose,
    /// so a complete filter runs although `AND` is offered after it.
    fn on_enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.text.read(cx);
        let before_cursor = text.text().slice(..text.cursor()).to_string();
        let is_in_word = before_cursor.chars().next_back().is_some_and(|last| !last.is_whitespace());
        if !text.completion_menu_state().open || is_in_word || self.is_choosing {
            return;
        }
        cx.stop_propagation();
        self.text.update(cx, |text, cx| text.dismiss_completion_overlay(cx));
        cx.emit(FilterSubmitted);
    }
}

impl Render for FilterField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let clear = (!self.text.read(cx).value().is_empty()).then(|| {
            Button::new("clear-filter")
                .ghost()
                .xsmall()
                .icon(IconName::X)
                .tooltip(tr!("Clear the filter"))
                .on_click(cx.listener(|field, _, window, cx| {
                    field.set_text(String::new(), window, cx);
                    cx.emit(FilterSubmitted);
                    cx.notify();
                }))
        });
        let editor = Editor::new(&self.text)
            .appearance(false)
            .aria_label(tr!("Filter"))
            // No space around the text, and as high as one line of it.
            .xsmall()
            .h(rems(1.125))
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone());
        h_flex()
            .w_full()
            .gap_1()
            .capture_action(cx.listener(Self::on_tab))
            .capture_action(cx.listener(Self::on_enter))
            .capture_action(cx.listener(|field, _: &MoveUp, _, cx| field.go_through_list(cx)))
            .capture_action(cx.listener(|field, _: &MoveDown, _, cx| field.go_through_list(cx)))
            .child(div().id("filter").flex_1().min_w_0().child(editor).test_support())
            .children(clear)
    }
}
