//! What one statement gave: rows, a plan, a short word or an error.

use gpui_kit::{
    component::{ActiveTheme as _, h_flex, spinner::Spinner, table::TableState, v_flex},
    *,
};

use super::{
    super::{
        export_button::ExportButton,
        grid::{Grid, data_table},
        grid_menu::grid_scope,
        parts::{error_text, message},
    },
    chart::ChartView,
    plan::render_plan,
};
use crate::workbench::explain::Step;

pub enum Shown {
    /// Its turn has not come.
    Waiting,
    Running,
    Rows {
        grid: Entity<TableState<Grid>>,
        chart: Option<Entity<ChartView>>,
        export: Entity<ExportButton>,
    },
    /// The statement ran and returned nothing.
    Done,
    Plan(Vec<Step>),
    Stopped,
    Failed(anyhow::Error),
    /// It may change data, and nobody allowed it yet.
    NeedsReview,
    /// The rows were dropped to free memory.
    PutAway,
}

pub struct Answer {
    /// As it stands in the editor, with the names of its parameters.
    pub statement: String,
    pub shown: Shown,
    /// Such as `20 rows in 3 ms`.
    pub status: String,
    /// The next run leaves it here.
    pub is_pinned: bool,
}

impl Answer {
    pub fn waiting(statement: String) -> Self {
        Self { statement, shown: Shown::Waiting, status: String::new(), is_pinned: false }
    }

    /// For the strip above several answers.
    pub fn title(&self, number: usize) -> String {
        const MAX_CHARS: usize = 24;
        let line = self.statement.split_whitespace().collect::<Vec<_>>().join(" ");
        let start: String = line.chars().take(MAX_CHARS).collect();
        let more = if line.chars().count() > MAX_CHARS { "…" } else { "" };
        format!("{number}  {start}{more}")
    }

    /// `button` stands below an error or a statement that waits for its review.
    pub fn render(&self, button: Option<AnyElement>, cx: &App) -> AnyElement {
        match &self.shown {
            Shown::Waiting => {
                message(tr!("Not run"), tr!("An earlier statement did not finish."), cx).into_any_element()
            }
            Shown::Running => h_flex().size_full().justify_center().child(Spinner::new()).into_any_element(),
            Shown::Rows { chart: Some(chart), .. } => chart.clone().into_any_element(),
            Shown::Rows { grid, .. } => {
                grid_scope(grid, cx).size_full().child(data_table(grid, cx)).into_any_element()
            }
            Shown::NeedsReview => message(tr!("Not run yet"), tr!("This statement may change data."), cx)
                .children(button)
                .into_any_element(),
            Shown::Done => {
                message(tr!("Done"), tr!("The statement returned no rows."), cx).into_any_element()
            }
            Shown::Plan(steps) => render_plan(steps, cx),
            Shown::Stopped => {
                message(tr!("Stopped"), tr!("The query was cancelled on the server."), cx).into_any_element()
            }
            Shown::PutAway => {
                message(tr!("Rows put away"), tr!("Run the query again to see them."), cx).into_any_element()
            }
            Shown::Failed(error) => v_flex()
                .p_3()
                .gap_3()
                .items_start()
                .child(error_text("query-error", format!("{error:#}"), cx).text_color(cx.theme().danger))
                .children(button)
                .into_any_element(),
        }
    }
}
