//! Finds text in the rows that are loaded, without asking the server.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        label::Label,
        table::TableState,
    },
    *,
};

use super::{
    editing::finish_cell,
    grid::{Grid, scroll_to_cell, select_cell},
};

const KEY_CONTEXT: &str = "SwaleFind";

actions!(swale, [CloseFind]);

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseFind, Some("SwaleFind > Input"))]);
}

#[derive(Clone, Copy)]
enum Direction {
    Next,
    Previous,
}

/// A line under the bar of a table, which is only there while someone searches.
pub struct FindRows {
    grid: Entity<TableState<Grid>>,
    /// None while it is closed.
    input: Option<(Entity<InputState>, Subscription)>,
    has_found: bool,
}

impl FindRows {
    pub fn new(grid: Entity<TableState<Grid>>) -> Self {
        Self { grid, input: None, has_found: true }
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Find in the loaded rows")));
            let events = cx.subscribe_in(&input, window, |find, _, event, _, cx| match event {
                InputEvent::PressEnter { shift: true, .. } => find.go(Direction::Previous, cx),
                InputEvent::PressEnter { .. } => find.go(Direction::Next, cx),
                InputEvent::Change => {
                    find.has_found = true;
                    cx.notify();
                }
                _ => {}
            });
            self.input = Some((input, events));
            self.has_found = true;
        }
        if let Some((input, _)) = &self.input {
            input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input = None;
        self.grid.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Selects the next cell with the text, and starts over at the end.
    fn go(&mut self, direction: Direction, cx: &mut Context<Self>) {
        let Some((input, _)) = &self.input else { return };
        let wanted = input.read(cx).value().to_lowercase();
        if wanted.is_empty() {
            return;
        }
        self.has_found = self.grid.update(cx, |table, cx| {
            finish_cell(table, cx);
            let from = table.selected_cell();
            let Some((row, column)) = find(table.delegate(), &wanted, from, direction) else { return false };
            select_cell(table, row, column, cx);
            scroll_to_cell(table, row, column, cx);
            true
        });
        cx.notify();
    }
}

/// `from` is a row and a place on screen, the answer a row and a column.
fn find(
    grid: &Grid,
    wanted: &str,
    from: Option<(usize, usize)>,
    direction: Direction,
) -> Option<(usize, usize)> {
    let shown = grid.shown_columns();
    let columns = shown.len();
    let cells = grid.row_count() * columns;
    let has_text =
        |cell: &usize| grid.text(cell / columns, shown[cell % columns]).to_lowercase().contains(wanted);
    let from = from.map(|(row, place)| row * columns + place);
    let found = match direction {
        Direction::Next => {
            let start = from.map_or(0, |cell| cell + 1).min(cells);
            (start..cells).chain(0..start).find(has_text)
        }
        Direction::Previous => {
            let start = from.unwrap_or(0).min(cells);
            (0..start).rev().chain((start..cells).rev()).find(has_text)
        }
    };
    found.map(|cell| (cell / columns, shown[cell % columns]))
}

impl Render for FindRows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((input, _)) = &self.input else { return div().into_any_element() };
        let muted = cx.theme().muted_foreground;
        let step = |id: &'static str, icon, tooltip: String, direction, cx: &mut Context<Self>| {
            Button::new(id)
                .ghost()
                .xsmall()
                .icon(icon)
                .tooltip(tooltip)
                .on_click(cx.listener(move |find, _, _, cx| find.go(direction, cx)))
        };
        let previous = step("find-previous", IconName::ChevronUp, tr!("Previous"), Direction::Previous, cx);
        let next = step("find-next", IconName::ChevronDown, tr!("Next"), Direction::Next, cx);
        let nothing = (!self.has_found).then(|| {
            Label::new(tr!("Not in the loaded rows")).id("find-nothing").text_xs().text_color(muted)
        });
        h_flex()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|find, _: &CloseFind, window, cx| find.close(window, cx)))
            .flex_shrink_0()
            .px_3()
            .py_1p5()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Input::new(input)
                    .id("find")
                    .aria_label(tr!("Find in the loaded rows"))
                    .small()
                    .text_xs()
                    .w(px(280.)),
            )
            .child(previous)
            .child(next)
            .child(
                Button::new("find-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .tooltip(tr!("Close"))
                    .on_click(cx.listener(|find, _, window, cx| find.close(window, cx))),
            )
            .children(nothing)
            .into_any_element()
    }
}
