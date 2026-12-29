//! The answer to a query as a line or as bars.

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        chart::{BarChart, LineChart},
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        table::TableState,
        v_flex,
    },
    *,
};

use super::super::{
    grid::Grid,
    parts::{bar, message},
};
use crate::{
    theme,
    workbench::chart::{Choice, Kind, MAX_POINTS, Point, number_columns, points, suggest},
};

pub struct ChartView {
    grid: Entity<TableState<Grid>>,
    /// None when there is no number to draw.
    choice: Option<Choice>,
}

impl ChartView {
    pub fn new(grid: Entity<TableState<Grid>>, cx: &App) -> Self {
        let table = grid.read(cx);
        let rows = table.delegate();
        let choice = suggest(rows.column_count(), rows.row_count(), |row, column| rows.rows.get(row, column));
        Self { grid, choice }
    }

    fn change(&mut self, change: impl FnOnce(&mut Choice), cx: &mut Context<Self>) {
        if let Some(choice) = &mut self.choice {
            change(choice);
            cx.notify();
        }
    }

    fn column_menu(
        &self,
        id: &'static str,
        label: String,
        columns: Vec<(Option<usize>, String)>,
        chosen: Option<usize>,
        choose: fn(&mut Choice, Option<usize>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let view = cx.entity().downgrade();
        Button::new(id).ghost().small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            let menu = menu.max_h(px(420.)).scrollable(true);
            columns.iter().fold(menu, |menu, (column, name)| {
                let (view, column) = (view.clone(), *column);
                let item = PopupMenuItem::new(name.clone()).checked(column == chosen);
                menu.item(item.on_click(move |_, _, cx| {
                    _ = view.update(cx, |view, cx| view.change(|choice| choose(choice, column), cx));
                }))
            })
        })
    }
}

impl Render for ChartView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let table = self.grid.read(cx);
        let grid = table.delegate();
        let Some(choice) = self.choice.clone() else {
            return message(tr!("Nothing to draw"), tr!("The rows have no column of numbers."), cx)
                .into_any_element();
        };
        let name = |column: usize| grid.column_name(column).to_owned();
        let value = |row: usize, column: usize| grid.rows.get(row, column);
        let points = points(&choice, grid.row_count(), value);
        let numbers = number_columns(grid.column_count(), grid.row_count(), value);
        let value_columns = numbers.into_iter().map(|column| (Some(column), name(column))).collect();
        let labels = (0..grid.column_count()).map(|column| (Some(column), name(column)));
        let label_columns = [(None, tr!("Row number"))].into_iter().chain(labels).collect();
        let value_name = name(choice.value);
        let label_name = choice.label.map_or(tr!("Row number"), name);
        let cut = (grid.row_count() > MAX_POINTS).then(|| tr!("First %{count} rows", count = MAX_POINTS));

        let kind = |id: &'static str, label: String, kind: Kind| {
            Button::new(id)
                .ghost()
                .small()
                .label(label)
                .selected(choice.kind == kind)
                .on_click(cx.listener(move |view, _, _, cx| view.change(|choice| choice.kind = kind, cx)))
        };
        let muted = cx.theme().muted_foreground;
        let (bars, line) = (kind("bars", tr!("Bars"), Kind::Bar), kind("line", tr!("Line"), Kind::Line));
        let values = self.column_menu(
            "chart-value",
            value_name.clone(),
            value_columns,
            Some(choice.value),
            |choice, column| choice.value = column.unwrap_or(choice.value),
            cx,
        );
        let by = self.column_menu(
            "chart-label",
            label_name,
            label_columns,
            choice.label,
            |choice, column| choice.label = column,
            cx,
        );
        let tools = bar(cx)
            .child(h_flex().child(bars).child(line))
            .child(h_flex().child(values).child(div().text_xs().text_color(muted).child(tr!("by"))).child(by))
            .child(div().flex_1())
            .child(div().text_xs().text_color(muted).children(cut));
        v_flex()
            .size_full()
            .child(tools)
            .child(div().flex_1().min_h_0().p_4().child(draw(points, choice.kind, value_name)))
            .into_any_element()
    }
}

fn draw(points: Vec<Point>, kind: Kind, name: String) -> AnyElement {
    let label = |point: &Point| SharedString::from(point.label.clone());
    let color = theme::number();
    match kind {
        Kind::Line => LineChart::new(points)
            .id("result-chart")
            .accessibility_label(name.clone())
            .name(name)
            .x(label)
            .y(|point: &Point| point.value)
            .stroke(color)
            .linear()
            .y_axis(true)
            .x_tick_count(8)
            .into_any_element(),
        Kind::Bar => BarChart::new(points)
            .id("result-chart")
            .accessibility_label(name.clone())
            .name(name)
            .band(label)
            .value(|point: &Point| point.value)
            .fill(move |_, _, _, _| color)
            .value_axis(true)
            .band_tick_count(12)
            .max_band_width(px(48.))
            .into_any_element(),
    }
}
