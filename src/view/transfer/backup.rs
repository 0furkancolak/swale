//! Backup and restore with the tools of the engine.

use std::{path::PathBuf, sync::Arc, sync::atomic::Ordering};

use anyhow::Result;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex, v_flex,
    },
    *,
};

use super::{
    super::{
        admin::{Loading, heading, readable_size},
        approval,
        parts::error_text,
    },
    DataArrived, choose_file, redraw_while_running, render_progress,
};
use crate::{
    db::{Engine, Server},
    guard::{Approval, Author, Change, Undo},
    runtime,
    transfer::{
        backup::{self, Backup, Existing},
        file::Progress,
        tools::{self, Login, Task, Tool},
    },
    undo::Outlook,
};

/// The tools, or the sentence that says what is missing.
struct Tools {
    login: Login,
    /// The database password. It only goes to the prompt of the tool.
    password: Option<String>,
    dump: Result<Tool, String>,
    restore: Result<Tool, String>,
}

enum Work {
    None,
    Running { what: String, progress: Arc<Progress>, _task: gpui_kit::Task<()>, _redraw: gpui_kit::Task<()> },
    Done(String),
    Failed(String),
}

pub struct BackupView {
    server: Arc<Server>,
    tools: Option<Arc<Tools>>,
    loading: Loading,
    work: Work,
    /// The file to restore, once it was looked at.
    chosen: Option<Arc<Backup>>,
    chosen_name: String,
    existing: Existing,
}

impl EventEmitter<DataArrived> for BackupView {}

impl BackupView {
    pub fn new(server: Arc<Server>, cx: &mut Context<Self>) -> Self {
        let asked = server.clone();
        let found = runtime::spawn(cx, async move { find_tools(&asked).await });
        let loading = Loading::Reading(cx.spawn(async move |view, cx| {
            let found = found.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.loading = match found {
                    Ok(tools) => {
                        view.tools = Some(Arc::new(tools));
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        }));
        Self {
            server,
            tools: None,
            loading,
            work: Work::None,
            chosen: None,
            chosen_name: String::new(),
            existing: Existing::Keep,
        }
    }

    /// Runs something that blocks, with a way to stop it.
    fn work(
        &mut self,
        what: String,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Progress) -> Result<String> + Send + 'static,
    ) {
        let progress = Arc::new(Progress::default());
        let running = progress.clone();
        let done = runtime::spawn_blocking(cx, move || work(&running));
        let task = cx.spawn(async move |view, cx| {
            let done = done.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.work = match done {
                    Ok(text) => Work::Done(text),
                    Err(error) => Work::Failed(format!("{error:#}")),
                };
                cx.emit(DataArrived);
                cx.notify();
            });
        });
        let redraw = redraw_while_running(cx);
        self.work = Work::Running { what, progress, _task: task, _redraw: redraw };
        cx.notify();
    }

    fn choose_backup_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tools) = &self.tools else { return };
        let ending = if self.server.engine() == Engine::Postgres { "dump" } else { "sql" };
        let suggested = format!("{}.{ending}", tools.login.database);
        let folder = std::env::home_dir().unwrap_or_default().join("Downloads");
        let chosen = cx.prompt_for_new_path(&folder, Some(&suggested));
        let choosing = cx.spawn_in(window, async move |view, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                _ = view.update(cx, |view, cx| view.back_up(path, cx));
            }
        });
        choosing.detach();
    }

    pub fn back_up(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(tools) = self.tools.clone() else { return };
        self.work(tr!("Written"), cx, move |progress| {
            let tool = tools.dump.as_ref().map_err(|missing| anyhow::anyhow!(missing.clone()))?;
            let size = backup::back_up(tool, &tools.login, tools.password.as_deref(), &path, progress)?;
            Ok(tr!("%{size} saved to %{path}", size = readable_size(size), path = path.display()))
        });
    }

    pub fn open_backup(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.chosen = None;
        self.chosen_name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let opened = runtime::spawn_blocking(cx, move || Backup::open(&path));
        let opening = cx.spawn(async move |view, cx| {
            let opened = opened.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                match opened {
                    Ok(backup) => {
                        view.chosen = Some(Arc::new(backup));
                        view.work = Work::None;
                    }
                    Err(error) => view.work = Work::Failed(format!("{error:#}")),
                }
                cx.notify();
            });
        });
        opening.detach();
        cx.notify();
    }

    fn review_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(tools), Some(chosen)) = (&self.tools, &self.chosen) else { return };
        let change = Change {
            statements: chosen.statements_to_approve(&tools.login, self.existing),
            rows: None,
            table: Some(tools.login.database.clone()),
            undo: Undo::RolledBack,
            author: Author::Person,
            outlook: Outlook::lost(tr!("Swale cannot undo a restore.")),
            more: None,
        };
        let view = cx.weak_entity();
        approval::ask(change, &self.server, window, cx, move |approval, _, cx| {
            _ = view.update(cx, |view, cx| view.restore(approval, cx));
        });
    }

    fn restore(&mut self, approval: Approval, cx: &mut Context<Self>) {
        let (Some(tools), Some(chosen)) = (self.tools.clone(), self.chosen.clone()) else { return };
        let (server, existing) = (self.server.clone(), self.existing);
        self.work(tr!("Restoring"), cx, move |progress| {
            let tool = tools.restore.as_ref().map_err(|missing| anyhow::anyhow!(missing.clone()))?;
            let password = tools.password.as_deref();
            chosen.restore(tool, &tools.login, password, existing, approval, &server, progress)?;
            Ok(tr!("Restored into %{database}", database = tools.login.database))
        });
    }

    // Rendering

    fn render_back_up(&self, tools: &Tools, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let content = match &tools.dump {
            Err(missing) => div().text_sm().child(missing.clone()).into_any_element(),
            Ok(tool) => h_flex()
                .gap_3()
                .child(
                    Button::new("back-up")
                        .outline()
                        .small()
                        .label(tr!("Back up %{database}", database = tools.login.database))
                        .disabled(self.is_running())
                        .on_click(cx.listener(|view, _, window, cx| view.choose_backup_path(window, cx))),
                )
                .child(div().text_sm().text_color(muted).child(tool.path.display().to_string()))
                .into_any_element(),
        };
        v_flex().gap_2().child(heading(tr!("Backup"), cx)).child(content)
    }

    fn render_restore(&self, tools: &Tools, cx: &mut Context<Self>) -> Div {
        let part = v_flex().gap_2().child(heading(tr!("Restore"), cx));
        if self.server.engine() != Engine::Postgres {
            let hint = tr!("This backup is a file of SQL, so Run SQL file restores it.");
            return part.child(div().text_sm().child(hint));
        }
        if let Err(missing) = &tools.restore {
            return part.child(div().text_sm().child(missing.clone()));
        }
        let choose = Button::new("choose-backup")
            .outline()
            .small()
            .label(tr!("Choose a backup"))
            .disabled(self.is_running())
            .on_click(cx.listener(|_, _, window, cx| {
                choose_file(window, cx, |view, path, _, cx| view.open_backup(path, cx));
            }));
        let Some(chosen) = &self.chosen else { return part.child(h_flex().child(choose)) };
        let facts = format!("{}, {}", self.chosen_name, readable_size(chosen.size));
        let replaces = Checkbox::new("replace-existing")
            .label(tr!("Drop the tables of the backup first when they exist here"))
            .checked(self.existing == Existing::Replace)
            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                view.existing = if *checked { Existing::Replace } else { Existing::Keep };
                cx.notify();
            }));
        let review = Button::new("review-restore")
            .primary()
            .small()
            .label(tr!("Review"))
            .disabled(self.is_running())
            .on_click(cx.listener(|view, _, window, cx| view.review_restore(window, cx)));
        part.child(h_flex().gap_3().child(choose).child(div().text_sm().child(facts)))
            .child(replaces)
            .child(h_flex().child(review))
    }

    fn is_running(&self) -> bool {
        matches!(self.work, Work::Running { .. })
    }

    fn render_work(&self, cx: &App) -> Option<AnyElement> {
        Some(match &self.work {
            Work::None => return None,
            Work::Running { what, progress, .. } => {
                let written = progress.bytes_read.load(Ordering::Relaxed);
                let label =
                    if written > 0 { format!("{what} {}", readable_size(written)) } else { what.clone() };
                let stopping = progress.clone();
                let stop = Button::new("stop-backup").outline().small().label(tr!("Stop"));
                let stop = stop.on_click(move |_, _, _| stopping.stop());
                render_progress(label, 0, None, stop, cx).p_0().into_any_element()
            }
            Work::Done(text) => div().text_sm().child(text.clone()).into_any_element(),
            Work::Failed(error) => error_text("backup-error", error.clone(), cx).into_any_element(),
        })
    }
}

impl Render for BackupView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(loading) = self.loading.render(cx) {
            return loading;
        }
        let Some(tools) = self.tools.clone() else { return div().into_any_element() };
        v_flex()
            .p_3()
            .gap_4()
            .child(self.render_back_up(&tools, cx))
            .child(self.render_restore(&tools, cx))
            .children(self.render_work(cx))
            .into_any_element()
    }
}

async fn find_tools(server: &Server) -> Result<Tools> {
    let (login, password) = Login::of(server).await?;
    let (version, _) = tools::version(server).await?;
    // Asks each installed tool for its version, which blocks.
    let found = tokio::task::spawn_blocking(move || {
        let find = |task| tools::find_tool(&login, version, task).map_err(|error| format!("{error:#}"));
        let (dump, restore) = (find(Task::BackUp), find(Task::Restore));
        Tools { login, password, dump, restore }
    });
    Ok(found.await?)
}
