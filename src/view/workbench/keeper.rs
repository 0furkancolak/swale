//! Writes down what is open, a moment after it changed, and hands it back at the next start.

use std::{path::PathBuf, time::Duration};

use gpui_kit::*;

use super::{TabsChanged, Workbench};
use crate::{
    runtime,
    settings::Settings,
    workbench::session::{SavedTabs, Session, SessionFile},
};

/// Typing does not write a file per letter.
const WRITE_AFTER: Duration = Duration::from_secs(1);

/// One for the whole app.
pub struct Keeper {
    file: SessionFile,
    session: Session,
    /// What the file holds, so that scrolling does not write it again.
    saved: Session,
    writing: Option<Task<()>>,
    /// The tabs that are open now.
    watched: Option<Watched>,
    _quit: Subscription,
}

struct Watched {
    connection_id: String,
    workbench: WeakEntity<Workbench>,
    _changed: Subscription,
}

impl Keeper {
    /// A session that cannot be read starts empty. It is only about comfort.
    pub fn new(data_folder: PathBuf, cx: &mut Context<Self>) -> Self {
        let file = SessionFile::in_data_folder(&data_folder);
        let session = file.load().unwrap_or_default();
        let quit = cx.on_app_quit(|keeper, cx| {
            // The last second of typing.
            keeper.collect(cx);
            _ = keeper.file.save(&keeper.session_to_save(cx));
            async {}
        });
        Self { file, saved: session.clone(), session, writing: None, watched: None, _quit: quit }
    }

    /// The connection that was open at the end of the last start.
    pub fn last_connection(&self) -> Option<&str> {
        self.session.open_connection.as_deref()
    }

    pub fn tabs_of(&self, connection_id: &str) -> Option<SavedTabs> {
        self.session.tabs_of(connection_id).cloned()
    }

    pub fn watch(&mut self, connection_id: String, workbench: &Entity<Workbench>, cx: &mut Context<Self>) {
        self.collect(cx);
        self.session.open_connection = Some(connection_id.clone());
        let changed = cx.subscribe(workbench, |keeper, _, _: &TabsChanged, cx| keeper.write_soon(cx));
        self.watched = Some(Watched { connection_id, workbench: workbench.downgrade(), _changed: changed });
        self.write_soon(cx);
    }

    /// The person went back to the list of connections. The tabs are kept for the next visit.
    pub fn stop_watching(&mut self, cx: &mut Context<Self>) {
        self.collect(cx);
        self.watched = None;
        self.session.open_connection = None;
        self.write_soon(cx);
    }

    /// After a connection was removed, its queries go too.
    pub fn forget(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        self.session.forget(connection_id);
        self.write_soon(cx);
    }

    pub fn collect(&mut self, cx: &App) {
        let Some(watched) = &self.watched else { return };
        if let Some(workbench) = watched.workbench.upgrade() {
            let tabs = workbench.read(cx).saved_tabs(cx);
            self.session.remember(&watched.connection_id, tabs);
        }
    }

    /// Nothing is written down for a person who does not want to go on from it.
    fn session_to_save(&self, cx: &App) -> Session {
        if cx.global::<Settings>().continues_last_session { self.session.clone() } else { Session::default() }
    }

    fn write_soon(&mut self, cx: &mut Context<Self>) {
        self.writing = Some(cx.spawn(async move |keeper, cx| {
            cx.background_executor().timer(WRITE_AFTER).await;
            _ = keeper.update(cx, |keeper, cx| {
                keeper.collect(cx);
                let (file, session) = (keeper.file.clone(), keeper.session_to_save(cx));
                if session == keeper.saved {
                    return;
                }
                keeper.saved = session.clone();
                // What cannot be written is only missed at the next start.
                drop(runtime::spawn_blocking(cx, move || file.save(&session)));
            });
        }));
    }
}
