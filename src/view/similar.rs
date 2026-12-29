//! The points closest to one of them, with their scores.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        spinner::Spinner,
        table::TableState,
        v_flex,
    },
    *,
};

use super::{
    grid::{Grid, data_table, new_grid_state, replace_grid},
    grid_menu::grid_scope,
    parts::{bar, message},
};
use crate::{db::edit::row_key, runtime};

/// The person wants to go back to the points.
pub struct SimilarClosed;

impl EventEmitter<SimilarClosed> for SimilarPoints {}

enum State {
    Searching { _task: Task<()> },
    Found,
    Failed(String),
}

pub struct SimilarPoints {
    title: String,
    state: State,
    found: Entity<TableState<Grid>>,
}

impl SimilarPoints {
    /// `row` and `vector` are places in the grid of all points.
    pub fn new(
        points: &Entity<TableState<Grid>>,
        row: usize,
        vector: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let found = cx.new(|cx| new_grid_state(window, cx));
        let points = points.read(cx).delegate();
        let title = tr!(
            "Most similar to %{row}, by %{vector}",
            row = points.text(row, 0),
            vector = points.column_name(vector)
        );
        let state = match &points.source {
            Some(source) => {
                let (source, vector) = (source.clone(), points.columns[vector].clone());
                let key = row_key(&source.table, &points.rows.row(row));
                let similar = runtime::spawn(cx, async move {
                    source.server.similar_points(&source.table, &key?, &vector).await
                });
                let task = cx.spawn(async move |view, cx| {
                    let similar = similar.await;
                    _ = view.update(cx, |view: &mut Self, cx| {
                        view.state = match similar {
                            Ok(similar) => {
                                replace_grid(&view.found, Grid::of_result(similar, cx), cx);
                                State::Found
                            }
                            Err(error) => State::Failed(format!("{error:#}")),
                        };
                        cx.notify();
                    });
                });
                State::Searching { _task: task }
            }
            None => State::Failed(tr!("There is no connection")),
        };
        Self { title, state, found }
    }
}

impl Render for SimilarPoints {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let close = Button::new("close-similar")
            .ghost()
            .small()
            .icon(IconName::X)
            .tooltip(tr!("Back to all points"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SimilarClosed)));
        let header =
            bar(cx).child(div().flex_1().min_w_0().truncate().child(self.title.clone())).child(close);
        let content = match &self.state {
            State::Searching { .. } => {
                h_flex().size_full().justify_center().child(Spinner::new().small()).into_any_element()
            }
            State::Found => {
                grid_scope(&self.found, cx).size_full().child(data_table(&self.found, cx)).into_any_element()
            }
            State::Failed(error) => {
                message(tr!("Similar points could not be found"), error.clone(), cx).into_any_element()
            }
        };
        v_flex()
            .size_full()
            .text_color(cx.theme().foreground)
            .child(header)
            .child(div().flex_1().min_h_0().child(content))
    }
}
