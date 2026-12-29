//! The pages about a whole database, as tabs of the workbench: the overview, health, changes and activity.
//!
//! A tab is made while the browser is busy, so what a page needs to know waits here.

use std::{
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Weak},
};

use gpui_kit::{assets::IconName, *};

use super::{
    activity::ActivityView,
    admin::{ManageView, StructureChanged},
    browser::{Browser, ConnectionLost},
    changes_page::{ChangesPage, WentBack},
    health::{AskAbout, HealthView},
    overview::{Chosen, Known, Overview},
    slow_queries::{OpenSlowQuery, SlowQueries},
    transfer::{DataArrived, Section, TransferView},
    workbench::{Tool, Workbench},
};
use crate::{connections::ConnectionStore, db::Server, health, workbench::history::History};

const OVERVIEW: &str = "overview";
const HEALTH: &str = "health";
const CHANGES: &str = "changes";
const ACTIVITY: &str = "activity";
const SLOW_QUERIES: &str = "slow-queries";

/// On the overview.
const RECENT_QUERIES: usize = 5;

/// What is known about one open database. The tabs keep the views.
struct Subject {
    server: Weak<Server>,
    known: Known,
    /// Its findings are on the overview too, so the server is examined only once.
    health: WeakEntity<HealthView>,
    overview: WeakEntity<Overview>,
    /// Outlives the view, for the dot on the button of the pages menu.
    problem_count: usize,
}

pub struct Pages {
    browser: WeakEntity<Browser>,
    workbench: Entity<Workbench>,
    /// By the name of the database.
    subjects: HashMap<String, Subject>,
    /// The change that the next page about changes takes back at once, after the usual review.
    pub undo_first: Option<String>,
    /// The next page for imports and backups begins with the backup.
    pub backup_first: bool,
}

impl Pages {
    pub fn new(browser: WeakEntity<Browser>, workbench: Entity<Workbench>) -> Self {
        Self { browser, workbench, subjects: HashMap::new(), undo_first: None, backup_first: false }
    }

    /// Before any tab can ask for a page about this database.
    pub fn learn(&mut self, database: &str, server: &Arc<Server>, known: Known, cx: &mut Context<Self>) {
        let before = self.subjects.get_mut(database).filter(|subject| subject.is_on(server));
        if let Some(subject) = before {
            _ = subject.overview.update(cx, |overview, cx| overview.set_known(known.clone(), cx));
            subject.known = known;
            return;
        }
        let subject = Subject {
            server: Arc::downgrade(server),
            known,
            health: WeakEntity::new_invalid(),
            overview: WeakEntity::new_invalid(),
            problem_count: 0,
        };
        self.subjects.insert(database.to_owned(), subject);
    }

    /// 0 also when nobody looked yet.
    pub fn problem_count(&self, database: &str) -> usize {
        self.subjects.get(database).map_or(0, |subject| subject.problem_count)
    }

    fn database_of(&self, server: &Arc<Server>) -> String {
        let found = self.subjects.iter().find(|(_, subject)| subject.is_on(server));
        found.map(|(name, _)| name.clone()).unwrap_or_default()
    }

    fn health(
        &mut self,
        server: &Arc<Server>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<HealthView> {
        let database = self.database_of(server);
        if let Some(view) = self.subjects.get(&database).and_then(|subject| subject.health.upgrade()) {
            return view;
        }
        let view = cx.new(|cx| HealthView::new(server.clone(), cx));
        if let Some(subject) = self.subjects.get_mut(&database) {
            subject.health = view.downgrade();
        }
        let examined = database.clone();
        cx.observe(&view, move |pages, view, cx| {
            let count = view.read(cx).results().map(|results| health::problems(results).len());
            if let (Some(count), Some(subject)) = (count, pages.subjects.get_mut(&examined)) {
                subject.problem_count = count;
                cx.notify();
            }
        })
        .detach();
        let workbench = self.workbench.downgrade();
        let ask =
            move |_: Entity<HealthView>, AskAbout(question): &AskAbout, window: &mut Window, cx: &mut App| {
                _ = workbench.update(cx, |workbench, cx| {
                    workbench.ask_about(&database, question.clone(), window, cx);
                });
            };
        window.subscribe(&view, cx, ask).detach();
        view
    }

    fn overview(
        &mut self,
        server: &Arc<Server>,
        recent: impl FnOnce() -> Vec<SharedString> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Overview> {
        let database = self.database_of(server);
        let health = self.health(server, window, cx);
        let known = self.subjects.get(&database).map(|subject| subject.known.clone()).unwrap_or_default();
        let view = cx.new(|cx| Overview::new(server, known, health, recent, window, cx));
        if let Some(subject) = self.subjects.get_mut(&database) {
            subject.overview = view.downgrade();
        }
        let (pages, browser, workbench) = (cx.entity(), self.browser.clone(), self.workbench.downgrade());
        let pages = pages.downgrade();
        let open = move |_: Entity<Overview>, chosen: &Chosen, window: &mut Window, cx: &mut App| {
            let in_workbench =
                |cx: &mut App, run: &mut dyn FnMut(&mut Workbench, &mut Context<Workbench>)| {
                    _ = workbench.update(cx, |workbench, cx| run(workbench, cx));
                };
            match chosen {
                Chosen::Health => {
                    let Some(pages) = pages.upgrade() else { return };
                    in_workbench(cx, &mut |workbench, cx| {
                        workbench.open_tool(&database, health_page(&pages), window, cx);
                    });
                }
                Chosen::Text(text) => in_workbench(cx, &mut |workbench, cx| {
                    workbench.start_from(&database, text.clone(), window, cx);
                }),
                Chosen::Query(text) => in_workbench(cx, &mut |workbench, cx| {
                    workbench.open_text(&database, text.clone(), window, cx);
                }),
                Chosen::Table { schema, name } => {
                    _ = browser.update(cx, |browser, cx| {
                        browser.open_named(&database, schema, name, window, cx);
                    });
                }
            }
        };
        window.subscribe(&view, cx, open).detach();
        view
    }
}

impl Subject {
    fn is_on(&self, server: &Arc<Server>) -> bool {
        std::ptr::eq(self.server.as_ptr(), Arc::as_ptr(server))
    }
}

/// The queries that ran last in this database, each once.
fn recent_queries(history: &History, database: &str) -> Vec<SharedString> {
    let mut recent: Vec<SharedString> = Vec::new();
    for entry in history.entries().unwrap_or_default() {
        let is_new = !recent.iter().any(|known| *known == entry.statement);
        if entry.database == database && is_new {
            recent.push(entry.statement.into());
        }
        if recent.len() == RECENT_QUERIES {
            break;
        }
    }
    recent
}

/// The caller names the folder of the history, because the workbench is busy while it makes a tab.
pub fn overview_page(pages: &Entity<Pages>, history: History) -> Tool {
    let pages = pages.downgrade();
    page(OVERVIEW, phrase!("Overview"), IconName::LayoutDashboard, move |server, window, cx| {
        let history = history.clone();
        let view = pages.update(cx, |pages, cx| {
            let database = pages.database_of(&server);
            pages.overview(&server, move || recent_queries(&history, &database), window, cx)
        });
        view.map_or_else(|_| cx.new(|_| Empty).into(), AnyView::from)
    })
}

pub fn health_page(pages: &Entity<Pages>) -> Tool {
    let pages = pages.downgrade();
    page(HEALTH, phrase!("Health"), IconName::HeartPulse, move |server, window, cx| {
        let view = pages.update(cx, |pages, cx| pages.health(&server, window, cx));
        view.map_or_else(|_| cx.new(|_| Empty).into(), AnyView::from)
    })
}

pub fn slow_queries_page(pages: &Entity<Pages>) -> Tool {
    let pages = pages.downgrade();
    page(SLOW_QUERIES, phrase!("Slow queries"), IconName::Clock, move |server, window, cx| {
        let about = pages.read_with(cx, |pages, _| (pages.database_of(&server), pages.workbench.downgrade()));
        let view = cx.new(|cx| SlowQueries::new(server, cx));
        if let Ok((database, workbench)) = about {
            let (asked_in, asked) = (database.clone(), workbench.clone());
            let ask = move |_: Entity<SlowQueries>, about: &AskAbout, window: &mut Window, cx: &mut App| {
                _ = asked.update(cx, |workbench, cx| {
                    workbench.ask_about(&asked_in, about.0.clone(), window, cx);
                });
            };
            window.subscribe(&view, cx, ask).detach();
            let open =
                move |_: Entity<SlowQueries>, query: &OpenSlowQuery, window: &mut Window, cx: &mut App| {
                    _ = workbench.update(cx, |workbench, cx| {
                        workbench.open_text(&database, query.0.clone(), window, cx);
                    });
                };
            window.subscribe(&view, cx, open).detach();
        }
        view.into()
    })
}

pub fn changes_page(pages: &Entity<Pages>) -> Tool {
    let pages = pages.downgrade();
    page(CHANGES, phrase!("Changes"), IconName::RotateCcwClock, move |server, window, cx| {
        let view = cx.new(|cx| ChangesPage::new(server, cx));
        reload_on::<_, WentBack>(&view, &pages, window, cx);
        let undo_first = pages.update(cx, |pages, _| pages.undo_first.take()).ok().flatten();
        if let Some(id) = undo_first {
            view.update(cx, |page, cx| page.look_back(id, window, cx));
        }
        view.into()
    })
}

pub fn manage_page(pages: &Entity<Pages>) -> Tool {
    let pages = pages.downgrade();
    page("manage", phrase!("Manage"), IconName::Settings2, move |server, window, cx| {
        let view = cx.new(|cx| ManageView::new(server, window, cx));
        reload_on::<_, StructureChanged>(&view, &pages, window, cx);
        view.into()
    })
}

pub fn transfer_page(pages: &Entity<Pages>) -> Tool {
    let pages = pages.downgrade();
    page("transfer", phrase!("Import and backup"), IconName::ArrowLeftRight, move |server, window, cx| {
        // Rows can be copied to these. Without the list the rest of the page still works.
        let connections = ConnectionStore::open_default().and_then(|store| store.load());
        let connections = connections.unwrap_or_default();
        let view = cx.new(|cx| TransferView::new(server, connections, window, cx));
        reload_on::<_, DataArrived>(&view, &pages, window, cx);
        let backup_first = pages.update(cx, |pages, _| std::mem::take(&mut pages.backup_first));
        if backup_first.unwrap_or(false) {
            view.update(cx, |view, cx| view.open(Section::Backup, window, cx));
        }
        view.into()
    })
}

/// It asks the server only while it is drawn, and again by itself.
pub fn activity_page(pages: &Entity<Pages>) -> Tool {
    let pages = pages.downgrade();
    page(ACTIVITY, phrase!("Activity"), IconName::Activity, move |server, window, cx| {
        let about = pages.read_with(cx, |pages, _| (pages.database_of(&server), pages.workbench.downgrade()));
        let view = cx.new(|cx| ActivityView::new(server, window, cx));
        if let Ok((database, workbench)) = about {
            let reconnect =
                move |_: Entity<ActivityView>, _: &ConnectionLost, _: &mut Window, cx: &mut App| {
                    _ = workbench.update(cx, |workbench, cx| workbench.lose_connection(&database, cx));
                };
            window.subscribe(&view, cx, reconnect).detach();
        }
        view.into()
    })
}

/// The tree and the open tables are old after such an event.
fn reload_on<View: EventEmitter<Event>, Event: 'static>(
    view: &Entity<View>,
    pages: &WeakEntity<Pages>,
    window: &mut Window,
    cx: &mut App,
) {
    let Ok(browser) = pages.read_with(cx, |pages, _| pages.browser.clone()) else { return };
    let reload = move |_: Entity<View>, _: &Event, window: &mut Window, cx: &mut App| {
        _ = browser.update(cx, |browser, cx| browser.rows_went_back(window, cx));
    };
    window.subscribe(view, cx, reload).detach();
}

fn page(
    key: &'static str,
    title: &'static str,
    icon: IconName,
    make: impl Fn(Arc<Server>, &mut Window, &mut App) -> AnyView + 'static,
) -> Tool {
    Tool { key, title, icon, make: Rc::new(make) }
}

/// What to do for one of these pages when the person loads it again.
pub enum Reloads {
    /// The names in the tree are on this page too.
    PageAndTree,
    Page,
    Nothing,
}

pub fn load_page_again(
    pages: &Entity<Pages>,
    workbench: &Entity<Workbench>,
    window: &mut Window,
    cx: &mut App,
) -> Reloads {
    let shown = workbench.read(cx);
    let (database, key) = (shown.current_database().to_owned(), shown.current_tool());
    if key == Some(CHANGES) {
        workbench.update(cx, |workbench, cx| workbench.make_tool_again(window, cx));
        return Reloads::Page;
    }
    if !matches!(key, Some(OVERVIEW | HEALTH)) {
        return Reloads::Nothing;
    }
    let health = pages.read(cx).subjects.get(&database).map(|subject| subject.health.clone());
    if let Some(health) = health {
        _ = health.update(cx, |health, cx| health.examine_again(cx));
    }
    if key == Some(HEALTH) {
        return Reloads::Page;
    }
    workbench.update(cx, |workbench, cx| workbench.make_tool_again(window, cx));
    Reloads::PageAndTree
}
