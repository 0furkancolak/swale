//! One row beside the others, with a line for each value and room for long ones.

use gpui_kit::{
    component::{
        ActiveTheme as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        label::Label,
        scroll::ScrollableElement as _,
        table::TableState,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    editing::{self, selected_rows},
    grid::Grid,
    parts::message,
};
use crate::theme;

const WIDTH: Pixels = px(300.);
const MAX_LINES: usize = 4;

/// Shows the selected row. The first one when there are several.
pub fn render_row_form(grid: &Entity<TableState<Grid>>, cx: &App) -> impl IntoElement + use<> {
    let table = grid.read(cx);
    let row = selected_rows(table, cx).first().copied().filter(|row| *row < table.delegate().row_count());
    let content = match row {
        Some(row) => {
            let columns = 0..table.delegate().column_count();
            v_flex()
                .p_1p5()
                .gap_0p5()
                .children(columns.map(|column| render_value(grid, row, column, cx)))
                .into_any_element()
        }
        None => message(tr!("No row selected"), tr!("Its values are shown here."), cx).into_any_element(),
    };
    div()
        .id("row-form")
        .flex_shrink_0()
        .w(WIDTH)
        .h_full()
        .border_l_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .overflow_y_scrollbar()
        .child(content)
}

/// A click opens the whole value, to change it where that is possible.
fn render_value(grid: &Entity<TableState<Grid>>, row: usize, column: usize, cx: &App) -> Button {
    let rows = grid.read(cx).delegate();
    let info = &rows.columns[column];
    let muted = cx.theme().muted_foreground;
    let stand_in = rows.stand_in(row, column);
    let text = stand_in.clone().unwrap_or_else(|| rows.text(row, column));
    let name = h_flex()
        .gap_1p5()
        .text_xs()
        .child(div().truncate().font_medium().child(info.name.clone()))
        .child(div().min_w_0().truncate().text_color(muted).child(info.data_type.clone()));
    let value = Label::new(text)
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .line_clamp(MAX_LINES)
        .when(info.is_numeric, |this| this.text_color(theme::number()))
        .when(stand_in.is_some(), |this| this.text_color(muted.opacity(0.6)));
    let table = grid.clone();
    Button::new(("row-value", column))
        .ghost()
        .w_full()
        .h_auto()
        .px_1p5()
        .py_1()
        .accessibility_label(info.name.clone())
        .child(v_flex().w_full().min_w_0().items_start().gap_0p5().child(name).child(value))
        .on_click(move |_, window, cx| {
            table.update(cx, |table, cx| editing::open_from_form(table, row, column, window, cx));
        })
}
