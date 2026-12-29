//! The screen that moves data in and out: files, scripts, backups and other databases.

mod backup;
mod copy;
mod destination;
mod import;
mod moving;
mod script;

use std::{path::PathBuf, sync::Arc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup},
        h_flex,
        progress::Progress as ProgressBar,
        v_flex,
    },
    *,
};

use super::{admin::readable_size, parts::bar};
use crate::{
    connections::Connection,
    db::{Engine, Server},
};
use backup::BackupView;
use copy::CopyView;
use import::ImportView;
use script::ScriptView;

/// How often a running piece of work is drawn again.
const REDRAWN_EVERY: Duration = Duration::from_millis(200);

/// Rows or tables arrived, so whoever lists them should read them again.
pub struct DataArrived;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Import,
    Script,
    Backup,
    Copy,
}

impl Section {
    const ALL: [Self; 4] = [Self::Import, Self::Script, Self::Backup, Self::Copy];

    fn label(self) -> String {
        match self {
            Self::Import => tr!("Import file"),
            Self::Script => tr!("Run SQL file"),
            Self::Backup => tr!("Backup"),
            Self::Copy => tr!("Copy to connection"),
        }
    }
}

/// Whether anything can be moved, so the button for it can be left out.
pub fn can_transfer(engine: Engine) -> bool {
    matches!(engine, Engine::Postgres | Engine::MySql)
}

pub struct TransferView {
    server: Arc<Server>,
    /// Where data can be copied to.
    connections: Vec<Connection>,
    section: Section,
    content: AnyView,
    _arrivals: Option<Subscription>,
}

impl EventEmitter<DataArrived> for TransferView {}

impl TransferView {
    pub fn new(
        server: Arc<Server>,
        connections: Vec<Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let first = cx.new(|cx| ImportView::new(server.clone(), window, cx));
        let arrivals = Some(cx.subscribe(&first, |_, _, DataArrived, cx| cx.emit(DataArrived)));
        Self { server, connections, section: Section::Import, content: first.into(), _arrivals: arrivals }
    }

    /// Opens a dropped file in the part of the screen that reads it.
    pub fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let is_script = path.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("sql"));
        self.open(if is_script { Section::Script } else { Section::Import }, window, cx);
        let content = self.content.clone();
        if let Ok(import) = content.clone().downcast::<ImportView>() {
            import.update(cx, |import, cx| import.open_file(path, window, cx));
        } else if let Ok(script) = content.downcast::<ScriptView>() {
            script.update(cx, |script, cx| script.open_file(path, cx));
        }
    }

    pub fn open(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.server.clone();
        self._arrivals = None;
        self.content = match section {
            Section::Import => {
                let import = cx.new(|cx| ImportView::new(server, window, cx));
                self._arrivals = Some(cx.subscribe(&import, |_, _, DataArrived, cx| cx.emit(DataArrived)));
                import.into()
            }
            Section::Script => {
                let script = cx.new(|_| ScriptView::new(server));
                self._arrivals = Some(cx.subscribe(&script, |_, _, DataArrived, cx| cx.emit(DataArrived)));
                script.into()
            }
            Section::Backup => {
                let backup = cx.new(|cx| BackupView::new(server, cx));
                self._arrivals = Some(cx.subscribe(&backup, |_, _, DataArrived, cx| cx.emit(DataArrived)));
                backup.into()
            }
            Section::Copy => {
                let connections = self.connections.clone();
                cx.new(|cx| CopyView::new(server, connections, window, cx)).into()
            }
        };
        self.section = section;
        cx.notify();
    }
}

impl Render for TransferView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections = Section::ALL.map(|section| {
            Button::new(section.label())
                .label(section.label())
                .selected(self.section == section)
                .on_click(cx.listener(move |view, _, window, cx| view.open(section, window, cx)))
        });
        v_flex()
            .size_full()
            .child(bar(cx).child(ButtonGroup::new("transfers").outline().small().children(sections)))
            .child(div().flex_1().min_h_0().child(self.content.clone()))
    }
}

/// Asks the system for one file.
fn choose_file<Owner: 'static>(
    window: &mut Window,
    cx: &mut Context<Owner>,
    on_chosen: impl FnOnce(&mut Owner, PathBuf, &mut Window, &mut Context<Owner>) + 'static,
) {
    let options = PathPromptOptions { files: true, directories: false, multiple: false, prompt: None };
    let chosen = cx.prompt_for_paths(options);
    let opening = cx.spawn_in(window, async move |owner, cx| {
        if let Ok(Ok(Some(paths))) = chosen.await
            && let Some(path) = paths.into_iter().next()
        {
            _ = owner.update_in(cx, |owner, window, cx| on_chosen(owner, path, window, cx));
        }
    });
    opening.detach();
}

/// Draws the owner again and again until the task is dropped.
fn redraw_while_running<Owner: 'static>(cx: &mut Context<Owner>) -> Task<()> {
    cx.spawn(async move |owner, cx| {
        loop {
            cx.background_executor().timer(REDRAWN_EVERY).await;
            if owner.update(cx, |_, cx| cx.notify()).is_err() {
                return;
            }
        }
    })
}

/// A bar and what it means. `total` is None when nobody knows it.
fn render_progress(label: String, done: u64, total: Option<u64>, stop: Button, cx: &App) -> Div {
    let mut progress = ProgressBar::new("transfer-progress").small().accessibility_label(label.clone());
    progress = match total.filter(|total| *total > 0) {
        Some(total) => progress.value((done as f64 / total as f64 * 100.).min(100.) as f32),
        None => progress.loading(true),
    };
    v_flex()
        .p_3()
        .gap_2()
        .max_w(px(560.))
        .child(
            h_flex()
                .gap_2()
                .text_sm()
                .child(div().flex_1().text_color(cx.theme().muted_foreground).child(label))
                .child(stop),
        )
        .child(progress)
}

/// `12.0 MB of 1.0 GB`
fn sizes(done: u64, total: u64) -> String {
    tr!("%{done} of %{total}", done = readable_size(done), total = readable_size(total))
}
