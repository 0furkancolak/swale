//! Writes a table or an answer to a file, and shows how far it is.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        label::Label,
        menu::{DropdownMenu as _, PopupMenuItem},
        table::TableState,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    format::format_row_count,
    grid::{Exported, Grid},
};
use crate::{
    export::{Format, Outcome, Progress, Target, export_result, export_table},
    runtime,
};

actions!(swale, [ExportRows]);

const REFRESH_INTERVAL: Duration = Duration::from_millis(200);

enum State {
    Idle,
    Running { progress: Arc<Progress>, _task: Task<()>, _refresh: Task<()> },
    Finished(SharedString),
    Failed(SharedString),
}

pub struct ExportButton {
    grid: Entity<TableState<Grid>>,
    /// Without the ending.
    file_name: String,
    state: State,
}

impl ExportButton {
    pub fn new(grid: Entity<TableState<Grid>>, file_name: String) -> Self {
        Self { grid, file_name, state: State::Idle }
    }

    /// For the key. The ending that the person gives the file decides between the formats.
    pub fn choose_file_and_format(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Running { .. }) {
            self.choose_file(Format::Csv, cx);
        }
    }

    fn choose_file(&mut self, format: Format, cx: &mut Context<Self>) {
        let ending = match format {
            Format::Csv => "csv",
            Format::JsonArray => "json",
            Format::JsonLines => "jsonl",
            Format::Markdown => "md",
            Format::Excel => "xlsx",
        };
        let name = format!("{}.{ending}", self.file_name.replace(['/', ':'], "_"));
        let home = std::env::home_dir().unwrap_or_default();
        let path = cx.prompt_for_new_path(&home.join("Downloads"), Some(&name));
        cx.spawn(async move |button, cx| {
            let Ok(path) = path.await else { return };
            _ = button.update(cx, |button, cx| match path {
                Ok(Some(path)) => {
                    let format = format_of(&path).unwrap_or(format);
                    button.start(path, format, cx);
                }
                Ok(None) => {}
                Err(error) => {
                    button.state = State::Failed(format!("{error:#}").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start(&mut self, path: PathBuf, format: Format, cx: &mut Context<Self>) {
        let progress = Arc::new(Progress::default());
        let exported = match self.grid.read(cx).delegate().exported() {
            Ok(exported) => exported,
            Err(error) => {
                self.state = State::Failed(format!("{error:#}").into());
                return cx.notify();
            }
        };
        let is_partial = matches!(&exported, Exported::Answer(answer) if answer.is_cut);
        let shared_progress = progress.clone();
        let outcome = runtime::spawn(cx, async move {
            let target = Target { path: &path, format };
            match exported {
                Exported::Table { server, table, selection } => {
                    export_table(&server, &table, &selection, target, &shared_progress).await
                }
                Exported::Answer(answer) => tokio::task::block_in_place(|| export_result(&answer, target)),
            }
        });
        let task = cx.spawn(async move |button, cx| {
            let outcome = outcome.await;
            _ = button.update(cx, |button, cx| button.finish(outcome, is_partial, cx));
        });
        let refresh = cx.spawn(async move |button, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                if button.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        self.state = State::Running { progress, _task: task, _refresh: refresh };
        cx.notify();
    }

    fn finish(&mut self, outcome: anyhow::Result<Outcome>, is_partial: bool, cx: &mut Context<Self>) {
        self.state = match outcome {
            Ok(Outcome::Finished { rows }) => {
                let rows = format_row_count(rows as usize, false, None);
                let status = match is_partial {
                    true => tr!("Exported the first %{rows}", rows),
                    false => tr!("Exported %{rows}", rows),
                };
                State::Finished(status.into())
            }
            Ok(Outcome::Stopped) => State::Finished(tr!("Export stopped").into()),
            Err(error) => State::Failed(tr!("Export failed: %{error}", error = format!("{error:#}")).into()),
        };
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let State::Running { progress, .. } = &self.state else { return };
        progress.stop();
        if let Ok(Exported::Table { server, .. }) = self.grid.read(cx).delegate().exported() {
            // Runs by itself. If it fails, the export still ends after the page it is reading.
            drop(runtime::spawn(cx, async move { server.cancel().await }));
        }
    }
}

/// None when the ending says nothing.
fn format_of(path: &Path) -> Option<Format> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "csv" => Some(Format::Csv),
        "json" => Some(Format::JsonArray),
        "jsonl" => Some(Format::JsonLines),
        "md" => Some(Format::Markdown),
        "xlsx" => Some(Format::Excel),
        _ => None,
    }
}

impl Render for ExportButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, color) = match &self.state {
            State::Idle => (None, cx.theme().muted_foreground),
            State::Running { progress, .. } => {
                let rows = format_row_count(progress.rows() as usize, false, None);
                (Some(tr!("Exported %{rows} so far", rows).into()), cx.theme().muted_foreground)
            }
            State::Finished(status) => (Some(status.clone()), cx.theme().muted_foreground),
            State::Failed(error) => (Some(error.clone()), cx.theme().danger),
        };
        let status = status.map(|status: SharedString| {
            div()
                .id("export-status-tip")
                .max_w(px(260.))
                .child(Label::new(status.clone()).id("export-status").truncate().text_xs().text_color(color))
                .tooltip(move |window, cx| Tooltip::new(status.clone()).build(window, cx))
        });
        let button = if let State::Running { .. } = self.state {
            Button::new("stop-export")
                .ghost()
                .small()
                .icon(IconName::Square)
                .tooltip(tr!("Stop the export"))
                .on_click(cx.listener(|button, _, _, cx| button.stop(cx)))
                .into_any_element()
        } else {
            let view = cx.entity();
            // Only tables listen to the key.
            let is_table = self.grid.read(cx).delegate().source.is_some();
            Button::new("export")
                .ghost()
                .small()
                .icon(IconName::Download)
                .map(|this| match is_table {
                    true => this.tooltip_with_action(tr!("Export"), &ExportRows, None),
                    false => this.tooltip(tr!("Export")),
                })
                .dropdown_menu(move |menu, _, _| {
                    let item = |label: String, format: Format| {
                        let view = view.clone();
                        PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            view.update(cx, |button, cx| button.choose_file(format, cx));
                        })
                    };
                    menu.item(item(tr!("Export as CSV"), Format::Csv))
                        .item(item(tr!("Export as JSON"), Format::JsonArray))
                        .item(item(tr!("Export as Excel"), Format::Excel))
                        .item(item(tr!("Export as Markdown"), Format::Markdown))
                })
                .into_any_element()
        };
        h_flex().flex_shrink_0().gap_2().children(status).child(button)
    }
}
