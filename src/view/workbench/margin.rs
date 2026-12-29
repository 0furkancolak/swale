//! The buttons beside the editor that run one statement each.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::EditorState,
    },
    *,
};

pub const WIDTH: Pixels = px(28.);

pub struct RunMargin {
    pub editor: Entity<EditorState>,
    /// The lines on which a statement begins, each once.
    pub lines: Vec<usize>,
    pub is_running: bool,
    pub on_run: Rc<dyn Fn(usize, &mut Window, &mut App)>,
}

impl RunMargin {
    /// Has to come after the editor, which knows only then where its lines are.
    pub fn render(self) -> impl IntoElement {
        let buttons = canvas(
            move |bounds, window, cx| self.place_buttons(bounds, window, cx),
            |_, buttons, window, cx| {
                for mut button in buttons {
                    button.paint(window, cx);
                }
            },
        );
        div().absolute().left_0().top_0().bottom_0().w(WIDTH).overflow_hidden().child(buttons.size_full())
    }

    fn place_buttons(&self, margin: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> Vec<AnyElement> {
        let editor = self.editor.read(cx);
        let Some(line_height) = editor.line_height() else { return Vec::new() };
        let top_of = |line: &usize| Some((*line, editor.row_bounds(*line)?.top()));
        let is_visible =
            |(_, top): &(usize, Pixels)| *top + line_height > margin.top() && *top < margin.bottom();
        let places: Vec<_> = self.lines.iter().filter_map(top_of).filter(is_visible).collect();
        let room = size(AvailableSpace::Definite(WIDTH), AvailableSpace::Definite(line_height));
        let buttons = places.into_iter().map(|(line, top)| {
            let mut button = self.button(line, line_height).into_any_element();
            button.prepaint_as_root(point(margin.left(), top), room, window, cx);
            button
        });
        buttons.collect()
    }

    fn button(&self, line: usize, line_height: Pixels) -> impl IntoElement {
        let on_run = self.on_run.clone();
        let button = Button::new(("run-statement", line))
            .ghost()
            .xsmall()
            .icon(IconName::Play)
            .accessibility_label(tr!("Run the statement on line %{line}", line = line + 1))
            .tooltip(tr!("Run this statement"))
            .disabled(self.is_running)
            .on_click(move |_, window, cx| on_run(line, window, cx));
        h_flex().w(WIDTH).h(line_height).justify_center().child(button)
    }
}
