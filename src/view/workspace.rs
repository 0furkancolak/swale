//! The window's frame: the page of saved connections, and the way in and out of an open one.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Sizable as _, TitleBar, WindowExt as _,
        button::{Button, ButtonVariant},
        h_flex,
        notification::Notification,
        spinner::Spinner,
        v_flex,
    },
    *,
};

use super::{
    browser::{Browser, Tool},
    connect_form::{ConnectForm, Submitted},
    connection_switch::ConnectionSwitch,
    connections_page::{ConnectionsPage, PageEvent},
    databases::Login,
    frame::{frame, search_on_top, window_buttons_space},
    keys::{
        FocusTree, NewConnection, OpenActivity, OpenBackup, OpenChanges, OpenDiagram, OpenHealth,
        OpenOverview, ReloadPage, SwitchArea, ToggleTree, UndoChange,
    },
    local_databases::{Chosen, LocalDatabases},
    menus::Quit,
    palette::{Choice, OpenPalette, open_palette},
    parts::{message, retry_button},
    practice::{self as practice_dialogs, Answer, Created},
    requests::Requests,
    sidebar::relation_icon,
    table_view::TableView,
    update_bar::{self, InstallAsked, UpdateBar},
    workbench::{Keeper, Recalled, Workbench, listen_to_tab_keys, tab_row},
};
use crate::{
    connections::{Connection, ConnectionStore},
    db::Relation,
    discovery::{self, login},
    find::rows_with_text,
    guard::Place,
    practice, runtime, secrets,
    settings::Settings,
    workbench::session::TableName,
};

/// How many of the tables opened last the quick search puts first.
const MAX_LAST_OPENED: usize = 8;

/// One server at a time, so what is not on screen takes no memory here and no slot on the server.
enum Screen {
    Connections,
    Connecting {
        connection: Connection,
        switch: Entity<ConnectionSwitch>,
        workbench: Entity<Workbench>,
        _task: Task<()>,
    },
    Failed {
        connection: Connection,
        switch: Entity<ConnectionSwitch>,
        workbench: Entity<Workbench>,
        error: String,
    },
    Open {
        connection: Connection,
        browser: Entity<Browser>,
    },
}

/// What the quick search can open.
#[derive(Clone)]
enum Found {
    Relation {
        database: String,
        relation: Relation,
    },
    Tool(Tool),
    /// The open table, showing only some of its rows.
    Rows {
        table: Entity<TableView>,
        filter: String,
    },
    /// A saved query or an earlier one. It opens and does not run.
    Recalled(Recalled),
    Connection(Connection),
    NewPractice,
    /// It runs on this Mac and is not saved.
    Local(discovery::Found),
}

pub struct Workspace {
    store: ConnectionStore,
    /// Err when the saved list could not be read. Nothing is saved then, so the file is not overwritten.
    connections: Result<Vec<Connection>, String>,
    screen: Screen,
    /// Writes down what is open, for the next start.
    keeper: Entity<Keeper>,
    form_subscription: Option<Subscription>,
    /// The list of connections.
    page: Entity<ConnectionsPage>,
    _page_events: Subscription,
    /// Its part about what runs on this Mac, while it is on screen.
    local_databases: Option<Subscription>,
    /// What Claude and other clients want from the person.
    requests: Entity<Requests>,
    /// To a local database that was chosen in the quick search.
    logging_in: Task<()>,
    updates: Entity<UpdateBar>,
    _install_asked: Subscription,
}

impl Workspace {
    pub fn new(store: ConnectionStore, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let closing = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            closing.update(cx, |workspace, cx| workspace.may_close(window, cx)).unwrap_or(true)
        });
        on_quit(window, cx);
        let shown = cx.weak_entity();
        listen_to_tab_keys(window, cx, move |cx| shown.upgrade()?.read(cx).workbench(cx));
        on_key::<OpenPalette>(window, cx, |workspace, window, cx| workspace.open_quick_search(window, cx));
        on_key::<NewConnection>(window, cx, |workspace, window, cx| workspace.open_form(None, window, cx));
        on_key::<ToggleTree>(window, cx, |workspace, window, cx| {
            workspace.in_browser(window, cx, Browser::toggle_tree)
        });
        on_key::<FocusTree>(window, cx, |workspace, window, cx| {
            workspace.in_browser(window, cx, Browser::focus_tree)
        });
        on_key::<SwitchArea>(window, cx, |workspace, window, cx| {
            workspace.in_browser(window, cx, Browser::switch_area)
        });
        on_key::<ReloadPage>(window, cx, |workspace, window, cx| {
            workspace.in_browser(window, cx, Browser::reload_page)
        });
        on_key::<OpenOverview>(window, cx, |workspace, window, cx| {
            workspace
                .in_browser(window, cx, |browser, window, cx| browser.open_tool(Tool::Overview, window, cx));
        });
        on_key::<OpenChanges>(window, cx, |workspace, window, cx| {
            workspace
                .in_browser(window, cx, |browser, window, cx| browser.open_tool(Tool::Changes, window, cx));
        });
        on_key::<OpenBackup>(window, cx, |workspace, window, cx| {
            workspace.in_browser(window, cx, Browser::open_backup);
        });
        on_key::<OpenDiagram>(window, cx, |workspace, window, cx| {
            workspace
                .in_browser(window, cx, |browser, window, cx| browser.open_tool(Tool::Diagram, window, cx));
        });
        on_key::<OpenHealth>(window, cx, |workspace, window, cx| {
            workspace
                .in_browser(window, cx, |browser, window, cx| browser.open_tool(Tool::Health, window, cx));
        });
        on_key::<OpenActivity>(window, cx, |workspace, window, cx| {
            workspace
                .in_browser(window, cx, |browser, window, cx| browser.open_tool(Tool::Activity, window, cx));
        });
        let (own_window, workspace) = (window.window_handle(), cx.entity().downgrade());
        App::on_action(cx, move |UndoChange(id): &UndoChange, cx| {
            let (workspace, id) = (workspace.clone(), id.clone());
            // The window is busy with the click until this returns.
            cx.defer(move |cx| {
                _ = own_window.update(cx, |_, window, cx| {
                    let browser = workspace.upgrade().and_then(|workspace| workspace.read(cx).browser());
                    if let Some(browser) = browser {
                        browser.update(cx, |browser, cx| browser.undo_change(id, window, cx));
                    }
                });
            });
        });
        let connections = store.load().map_err(|error| format!("{error:#}"));
        let listed = connections.as_deref().unwrap_or_default().to_vec();
        let page = cx.new(|cx| ConnectionsPage::new(listed, window, cx));
        let page_events = cx.subscribe_in(&page, window, Self::on_page_event);
        let keeper = cx.new(|cx| Keeper::new(store.folder(), cx));
        let (own, folder) = (cx.weak_entity(), store.folder());
        let requests = cx.new(|cx| Requests::new(own, folder, cx));
        let updates = cx.new(|cx| UpdateBar::new(update_look(cx), cx));
        let install_asked =
            cx.subscribe_in(&updates, window, |workspace, _, _: &InstallAsked, window, cx| {
                workspace.leave(window, cx, |workspace, _, cx| {
                    workspace.updates.update(cx, UpdateBar::install_now)
                });
            });
        let mut workspace = Self {
            store,
            connections,
            screen: Screen::Connections,
            keeper,
            form_subscription: None,
            page,
            _page_events: page_events,
            local_databases: None,
            requests,
            logging_in: Task::ready(()),
            updates,
            _install_asked: install_asked,
        };
        workspace.open_last(window, cx);
        workspace
    }

    /// Goes on where the last start ended. A single connection is the only answer there is.
    fn open_last(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.keeper.read(cx).last_connection().map(str::to_owned);
        let continues = cx.global::<Settings>().continues_last_session;
        let last = last.filter(|_| continues);
        let connections = self.connections();
        let last = connections.iter().find(|connection| Some(&connection.id) == last.as_ref());
        let only = if let [only] = connections { Some(only) } else { None };
        if let Some(connection) = last.or(only).cloned() {
            self.start_opening(connection, window, cx);
        } else {
            self.look_for_local_databases(window, cx);
        }
    }

    /// It is there before the connection is, and stays when that fails.
    pub fn workbench(&self, cx: &App) -> Option<Entity<Workbench>> {
        match &self.screen {
            Screen::Connections => None,
            Screen::Connecting { workbench, .. } | Screen::Failed { workbench, .. } => {
                Some(workbench.clone())
            }
            Screen::Open { browser, .. } => Some(browser.read(cx).workbench().clone()),
        }
    }

    pub fn browser(&self) -> Option<Entity<Browser>> {
        if let Screen::Open { browser, .. } = &self.screen { Some(browser.clone()) } else { None }
    }

    fn in_browser(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: fn(&mut Browser, &mut Window, &mut Context<Browser>),
    ) {
        if let Some(browser) = self.browser() {
            browser.update(cx, |browser, cx| run(browser, window, cx));
        }
    }

    pub fn connections(&self) -> &[Connection] {
        self.connections.as_deref().unwrap_or_default()
    }

    fn connection(&self) -> Option<&Connection> {
        match &self.screen {
            Screen::Connections => None,
            Screen::Connecting { connection, .. }
            | Screen::Failed { connection, .. }
            | Screen::Open { connection, .. } => Some(connection),
        }
    }

    // Opening

    fn show(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        // It would keep looking behind an open connection.
        self.local_databases = None;
        self.page.update(cx, |page, cx| page.set_local_databases(None, cx));
        cx.notify();
    }

    /// Again after each change, because the list says which of them are saved.
    fn look_for_local_databases(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.connections().to_vec();
        let list = cx.new(|cx| LocalDatabases::new(saved, cx).shows_all());
        let chosen = cx.subscribe_in(&list, window, |workspace, _, chosen, window, cx| match chosen {
            Chosen::Saved(connection) => workspace.open(connection.clone(), window, cx),
            Chosen::LoggedIn(connection) => workspace.keep_and_open(connection.clone(), window, cx),
            Chosen::Unopened { found, reason } => {
                workspace.open_form_for(found, reason.clone(), window, cx);
            }
        });
        self.local_databases = Some(chosen);
        self.page.update(cx, |page, cx| page.set_local_databases(Some(list), cx));
    }

    /// Only the password is left to type. The reason says why logging in did not work without it.
    fn open_form_for(
        &mut self,
        found: &discovery::Found,
        reason: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = cx.new(|cx| ConnectForm::new(None, window, cx));
        form.update(cx, |form, cx| form.fill_found(found, reason, window, cx));
        self.show_form(tr!("Add connection"), form, window, cx);
    }

    /// The quick search is closed by now, so a note says what goes on.
    fn log_in_to(&mut self, found: discovery::Found, window: &mut Window, cx: &mut Context<Self>) {
        /// Names the note.
        struct LoggingIn;
        // The database is somewhere else, so nothing is tried there.
        if found.is_tunnel {
            self.open_form_for(&found, None, window, cx);
            return;
        }
        let note = Notification::info(tr!("Logging in to %{name}", name = found.name));
        window.push_notification(note.id::<LoggingIn>().autohide(false), cx);
        let logged_in = runtime::spawn_while_wanted(cx, login::log_in(found.clone()));
        self.logging_in = cx.spawn_in(window, async move |workspace, cx| {
            let logged_in = logged_in.await;
            _ = workspace.update_in(cx, |workspace, window, cx| {
                window.remove_notification::<LoggingIn>(cx);
                match logged_in {
                    Ok(connection) => workspace.keep_and_open(connection, window, cx),
                    Err(error) => workspace.open_form_for(&found, Some(format!("{error:#}")), window, cx),
                }
            });
        });
    }

    fn on_page_event(
        &mut self,
        _: &Entity<ConnectionsPage>,
        event: &PageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PageEvent::Add => self.open_form(None, window, cx),
            PageEvent::AddPractice => self.open_practice_form(window, cx),
            PageEvent::Open(connection) => self.open(connection.clone(), window, cx),
            PageEvent::Edit(connection) => self.open_form(Some(connection.clone()), window, cx),
            PageEvent::Remove(connection) => self.confirm_removal(connection.clone(), window, cx),
            PageEvent::Changed(changed) => {
                if let Ok(connections) = &mut self.connections {
                    connections.clone_from(changed);
                    self.save_connections(window, cx);
                }
            }
        }
    }

    pub fn open(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, move |workspace, window, cx| {
            workspace.start_opening(connection.clone(), window, cx);
        });
    }

    fn start_opening(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        let place = Place::new(connection.clone(), String::new());
        let workspace = cx.entity().downgrade();
        let switch = cx.new(|cx| ConnectionSwitch::new(place.clone(), workspace, cx));
        // The tabs go with the screen, so they are noted before it does.
        self.keeper.update(cx, |keeper, cx| keeper.collect(cx));
        let saved = self.keeper.read(cx).tabs_of(&connection.id).unwrap_or_default();
        let last_database = saved.database.clone();
        let (folder, id) = (self.store.folder(), connection.id.clone());
        let workbench = cx.new(|cx| Workbench::new(folder, id.clone(), last_database.clone(), cx));
        workbench.update(cx, |workbench, cx| workbench.restore(saved, window, cx));
        self.keeper.update(cx, |keeper, cx| keeper.watch(id, &workbench, cx));
        let login = Login { connection: connection.clone() };
        let opened = runtime::spawn(cx, login.open_first(last_database));
        let task = cx.spawn_in(window, {
            let (connection, switch, workbench) = (connection.clone(), switch.clone(), workbench.clone());
            async move |workspace, cx| {
                let opened = opened.await;
                _ = workspace.update_in(cx, |workspace, window, cx| {
                    let opened = opened.map(|opened| {
                        cx.new(|cx| {
                            Browser::new(opened, place, switch.clone(), workbench.clone(), window, cx)
                        })
                    });
                    workspace.screen = match opened {
                        Ok(browser) => Screen::Open { connection, browser },
                        Err(error) => {
                            Screen::Failed { connection, switch, workbench, error: format!("{error:#}") }
                        }
                    };
                    cx.notify();
                });
            }
        });
        self.show(Screen::Connecting { connection, switch, workbench, _task: task }, cx);
    }

    fn open_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection().cloned() {
            self.open(connection, window, cx);
        }
    }

    /// Asks first when rows were edited and not saved.
    pub fn leave(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        go_on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let workspace = cx.weak_entity();
        let go_on = move |window: &mut Window, cx: &mut App| {
            _ = workspace.update(cx, |workspace, cx| go_on(workspace, window, cx));
        };
        match self.workbench(cx) {
            Some(workbench) => workbench.update(cx, |workbench, cx| workbench.leave(window, cx, go_on)),
            None => window.defer(cx, go_on),
        }
    }

    /// Whether the window may close now. When it may not, the person is asked, and a yes closes it.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let has_changes = self.workbench(cx).is_some_and(|workbench| workbench.read(cx).has_changes(cx));
        if has_changes {
            self.leave(window, cx, |_, window, _| window.remove_window());
        }
        !has_changes
    }

    pub fn show_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, |workspace, window, cx| {
            workspace.keeper.update(cx, |keeper, cx| keeper.stop_watching(cx));
            workspace.show(Screen::Connections, cx);
            workspace.look_for_local_databases(window, cx);
        });
    }

    // Quick search

    fn open_quick_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut choices = Vec::new();
        if let Some(browser) = self.browser() {
            let browser = browser.read(cx);
            let workbench = browser.workbench().read(cx);
            let opened_before: Vec<_> = workbench.last_opened().take(MAX_LAST_OPENED).collect();
            let mut last_opened = Vec::new();
            for tool in browser.tools() {
                choices.push(Choice {
                    icon: tool.icon(),
                    name: tool.label().into(),
                    detail: browser.current_database().to_owned().into(),
                    value: Found::Tool(tool),
                });
            }
            for (database, relation) in browser.relations() {
                let place = [database, relation.schema.as_str()];
                // An engine without databases or schemas leaves them empty, and MySQL names both alike.
                let mut place: Vec<&str> = place.into_iter().filter(|part| !part.is_empty()).collect();
                place.dedup();
                let choice = Choice {
                    icon: relation_icon(relation.kind),
                    name: relation.name.clone().into(),
                    detail: place.join(" / ").into(),
                    value: Found::Relation { database: database.to_owned(), relation: relation.clone() },
                };
                let is_it = |table: &&TableName| {
                    table.database == database
                        && table.schema == relation.schema
                        && table.name == relation.name
                };
                match opened_before.iter().position(is_it) {
                    Some(age) => last_opened.push((age, choice)),
                    None => choices.push(choice),
                }
            }
            for recalled in workbench.recalled() {
                choices.push(Choice {
                    icon: recalled.icon.clone(),
                    name: recalled.name.clone(),
                    detail: recalled.detail.clone(),
                    value: Found::Recalled(recalled),
                });
            }
            // The first ones are what an empty search field shows.
            last_opened.sort_by_key(|(age, _)| *age);
            choices.splice(0..0, last_opened.into_iter().map(|(_, choice)| choice));
        }
        for connection in self.connections() {
            choices.push(Choice {
                icon: IconName::Database,
                name: connection.name.clone().into(),
                detail: tr!("Connection").into(),
                value: Found::Connection(connection.clone()),
            });
        }
        choices.push(Choice {
            icon: IconName::Plus,
            name: tr!("New practice database").into(),
            detail: tr!("An empty SQLite file to try things in").into(),
            value: Found::NewPractice,
        });
        let workspace = cx.entity().downgrade();
        let on_choose = move |found, window: &mut Window, cx: &mut App| {
            _ = workspace.update(cx, |workspace, cx| workspace.open_found(found, window, cx));
        };
        let rows = self.browser().and_then(|browser| {
            let (table, name) = browser.read(cx).workbench().read(cx).shown_table()?;
            let (engine, columns) = table.read(cx).engine_and_columns(cx)?;
            Some((table, SharedString::from(name.to_owned()), engine, columns))
        });
        let choice_for_text = move |text: &str| {
            let (table, table_name, engine, columns) = rows.as_ref()?;
            Some(Choice {
                icon: IconName::ListFilter,
                name: tr!("Find “%{text}” in the rows", text).into(),
                detail: table_name.clone(),
                value: Found::Rows { table: table.clone(), filter: rows_with_text(*engine, columns, text)? },
            })
        };
        let palette = open_palette(choices, choice_for_text, on_choose, window, cx);
        // Looking takes a moment, and nobody waits for it.
        let local = runtime::spawn(cx, async { Ok(discovery::find().await) });
        let saved = self.connections().to_vec();
        cx.spawn(async move |_, cx| {
            let Ok(local) = local.await else { return };
            let unknown = local.into_iter().filter(|found| found.saved_in(&saved).is_none());
            let choices = unknown.map(|found| Choice {
                icon: IconName::Database,
                name: tr!("Connect to %{name}", name = found.name).into(),
                detail: format!("{}, {}", found.product_label(), found.address()).into(),
                value: Found::Local(found),
            });
            let choices = choices.collect();
            palette.update(cx, |palette, cx| palette.add(choices, cx));
        })
        .detach();
    }

    fn open_found(&mut self, found: Found, window: &mut Window, cx: &mut Context<Self>) {
        match found {
            Found::Relation { database, relation } => {
                if let Some(browser) = self.browser() {
                    browser.update(cx, |browser, cx| {
                        browser.open_relation(&database, &relation, window, cx);
                    });
                }
            }
            Found::Tool(tool) => {
                if let Some(browser) = self.browser() {
                    browser.update(cx, |browser, cx| browser.open_tool(tool, window, cx));
                }
            }
            Found::Rows { table, filter } => {
                table.update(cx, |table, cx| table.apply_filter(filter, window, cx));
            }
            Found::Recalled(recalled) => {
                if let Some(browser) = self.browser() {
                    let database = browser.read(cx).current_database().to_owned();
                    let workbench = browser.read(cx).workbench().clone();
                    workbench.update(cx, |workbench, cx| {
                        workbench.open_recalled(&database, recalled, window, cx);
                    });
                }
            }
            Found::Connection(connection) => self.open(connection, window, cx),
            Found::NewPractice => self.open_practice_form(window, cx),
            Found::Local(found) => self.log_in_to(found, window, cx),
        }
    }

    // Managing

    pub fn open_form(&mut self, edited: Option<Connection>, window: &mut Window, cx: &mut Context<Self>) {
        let title = if edited.is_some() { tr!("Edit connection") } else { tr!("Add connection") };
        let is_new = edited.is_none();
        let form = cx.new(|cx| ConnectForm::new(edited, window, cx));
        if is_new {
            let saved = self.connections().to_vec();
            form.update(cx, |form, cx| form.offer_local_databases(saved, window, cx));
        }
        self.show_form(title, form, window, cx);
    }

    fn show_form(
        &mut self,
        title: String,
        form: Entity<ConnectForm>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.form_subscription = Some(cx.subscribe_in(&form, window, Self::on_submitted));
        let needs_focus = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if needs_focus.replace(false) {
                form.read(cx).first_field(cx).focus(window, cx);
            }
            let submitted_form = form.clone();
            dialog
                .title(title.clone())
                .w(px(520.))
                .child(form.clone())
                // Enter lands here. The dialog stays open until the connection works.
                .on_ok(move |_, _, cx| {
                    submitted_form.update(cx, |form, cx| form.connect(cx));
                    false
                })
        });
    }

    fn on_submitted(
        &mut self,
        _: &Entity<ConnectForm>,
        submitted: &Submitted,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.close_dialog(cx);
        let connection = submitted.connection.clone();
        self.keep_connection(connection.clone(), window, cx);
        #[cfg(target_os = "macos")]
        super::connections_menu::update_icloud_copy(&connection, window, cx);
        if submitted.opens_it {
            self.open(connection, window, cx);
        }
    }

    pub fn keep_connection(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(connections) = &mut self.connections else { return };
        match connections.iter_mut().find(|saved| saved.id == connection.id) {
            Some(saved) => *saved = connection,
            None => connections.push(connection),
        }
        self.save_connections(window, cx);
        cx.notify();
    }

    fn save_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections().to_vec();
        self.page.update(cx, |page, cx| page.set_connections(connections, cx));
        if let Err(error) = self.store.save(self.connections()) {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
        }
        if self.local_databases.is_some() {
            self.look_for_local_databases(window, cx);
        }
    }

    fn open_practice_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The list is not saved then, so a new file would be lost from sight.
        let Ok(connections) = &self.connections else { return };
        let form =
            practice_dialogs::open_form(practice::free_name(&tr!("Practice"), connections), window, cx);
        self.form_subscription =
            Some(cx.subscribe_in(&form, window, |workspace, _, Created(connection), window, cx| {
                window.close_dialog(cx);
                workspace.keep_and_open(connection.clone(), window, cx);
            }));
    }

    fn keep_and_open(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_connection(connection.clone(), window, cx);
        self.open(connection, window, cx);
    }

    pub fn duplicate_practice(
        &mut self,
        connection: &Connection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = practice::path_of(&connection.url) else { return };
        let name =
            practice::free_name(&tr!("%{connection} copy", connection = connection.name), self.connections());
        let copied = runtime::spawn_blocking(cx, move || practice::duplicate(&path, &name));
        cx.spawn_in(window, async move |workspace, cx| {
            let copied = copied.await;
            _ = workspace.update_in(cx, |workspace, window, cx| match copied {
                Ok(copy) => workspace.keep_and_open(copy, window, cx),
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
    }

    pub fn confirm_starting_over(
        &mut self,
        connection: Connection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        let title = tr!("Start %{connection} over?", connection = connection.name);
        let start_over = Answer::new("start-over", tr!("Start over"), move |window, cx| {
            _ = workspace.update(cx, |workspace, cx| workspace.start_over(connection.clone(), window, cx));
        });
        let description = tr!("Every table and row in it is deleted. This cannot be undone.");
        practice_dialogs::ask(title, description, vec![start_over.loses_data()], window, cx);
    }

    fn start_over(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = practice::path_of(&connection.url) else { return };
        let emptied = runtime::spawn_blocking(cx, move || practice::start_over(&path));
        cx.spawn_in(window, async move |workspace, cx| {
            let emptied = emptied.await;
            _ = workspace.update_in(cx, |workspace, window, cx| match emptied {
                // What is open still reads the old file.
                Ok(()) => workspace.start_opening(connection, window, cx),
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
    }

    fn confirm_practice_removal(
        &mut self,
        connection: &Connection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = |id, label, moves_file: bool| {
            let (workspace, connection) = (cx.entity().downgrade(), connection.clone());
            Answer::new(id, label, move |window, cx| {
                _ = workspace.update(cx, |workspace, cx| {
                    if moves_file {
                        workspace.remove_with_file(&connection, window, cx);
                    } else {
                        workspace.remove_connection(&connection.id, window, cx);
                    }
                });
            })
        };
        let (trash_file, description) = if cfg!(windows) {
            (
                tr!("Recycle the file"),
                tr!("It leaves the list. Its file can stay where it is or go to the Recycle Bin."),
            )
        } else {
            (
                tr!("Move the file to the Trash"),
                tr!("It leaves the list. Its file can stay where it is or go to the Trash."),
            )
        };
        let keeps_file = answer("keep-file", tr!("Keep the file"), false);
        let moves_file = answer("trash-file", trash_file, true).loses_data();
        let title = tr!("Remove %{connection}?", connection = connection.name);
        practice_dialogs::ask(title, description, vec![keeps_file, moves_file], window, cx);
    }

    /// The connection stays in the list when its file cannot be moved.
    fn remove_with_file(&mut self, connection: &Connection, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = practice::path_of(&connection.url) else { return };
        let connection_id = connection.id.clone();
        let moved = runtime::spawn_blocking(cx, move || practice::move_to_trash(&path));
        cx.spawn_in(window, async move |workspace, cx| {
            let moved = moved.await;
            _ = workspace.update_in(cx, |workspace, window, cx| match moved {
                Ok(()) => workspace.remove_connection(&connection_id, window, cx),
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
    }

    fn confirm_removal(&mut self, connection: Connection, window: &mut Window, cx: &mut Context<Self>) {
        if practice::path_of(&connection.url).is_some() {
            self.confirm_practice_removal(&connection, window, cx);
            return;
        }
        let workspace = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let workspace = workspace.clone();
            let connection_id = connection.id.clone();
            alert
                .title(tr!("Remove %{connection}?", connection = connection.name))
                .description(tr!("Its saved password is deleted too. The database itself is not touched."))
                .show_cancel(true)
                .ok_text(tr!("Remove"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    _ = workspace.update(cx, |workspace, cx| {
                        workspace.remove_connection(&connection_id, window, cx);
                    });
                    true
                })
        });
    }

    fn remove_connection(&mut self, connection_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(connections) = &mut self.connections else { return };
        connections.retain(|connection| connection.id != connection_id);
        self.save_connections(window, cx);
        self.keeper.update(cx, |keeper, cx| keeper.forget(connection_id, cx));
        cx.notify();

        let connection_id = connection_id.to_owned();
        let deleted = runtime::spawn_blocking(cx, move || secrets::delete(&connection_id));
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = deleted.await {
                _ = cx.update(|window, cx| {
                    window.push_notification(Notification::error(format!("{error:#}")), cx);
                });
            }
        })
        .detach();
    }

    // Rendering

    fn render_screen(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.screen {
            Screen::Connections => v_flex()
                .size_full()
                .child(TitleBar::new().h(px(44.)).border_b_0())
                .child(div().flex_1().min_h_0().child(self.render_connections(cx)))
                .into_any_element(),
            Screen::Connecting { connection, switch, workbench, .. } => {
                let title = tr!("Connecting to %{connection}", connection = connection.name);
                let page = message(title, "", cx).child(Spinner::new());
                self.render_closed(switch, workbench, page, window, cx)
            }
            Screen::Failed { connection, switch, workbench, error } => {
                let edited = connection.clone();
                let edit =
                    Button::new("edit-failed").outline().small().label(tr!("Edit connection")).on_click(
                        cx.listener(move |workspace, _, window, cx| {
                            workspace.open_form(Some(edited.clone()), window, cx);
                        }),
                    );
                let retry =
                    cx.listener(|workspace, _: &ClickEvent, window, cx| workspace.open_again(window, cx));
                let buttons = h_flex().pt_2().gap_2().child(retry_button(retry)).child(edit);
                let title = tr!("Could not connect to %{connection}", connection = connection.name);
                let page = message(title, error.clone(), cx).child(buttons);
                self.render_closed(switch, workbench, page, window, cx)
            }
            Screen::Open { browser, .. } => browser.clone().into_any_element(),
        }
    }

    /// The same frame as with an open connection, so that nothing jumps when it opens, and the way to the
    /// others is where it always is. The tabs show that nothing is lost.
    fn render_closed(
        &self,
        switch: &Entity<ConnectionSwitch>,
        workbench: &Entity<Workbench>,
        page: Div,
        window: &Window,
        cx: &mut App,
    ) -> AnyElement {
        // There is nothing to search yet, but its row keeps its place.
        let top = if window.is_fullscreen() { search_on_top(div()) } else { window_buttons_space(window) };
        let sidebar = v_flex().size_full().px_2().child(top).child(switch.clone());
        let tabs = tab_row(workbench, cx).into_any_element();
        frame(Some(sidebar.into_any_element()), Some(tabs), page.into_any_element(), window, cx)
            .into_any_element()
    }

    fn render_connections(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Err(error) = &self.connections {
            let hint = tr!("%{error}. Fix or move the file, then open Swale again.", error);
            return message(tr!("Your saved connections could not be read"), hint, cx).into_any_element();
        }
        self.page.clone().into_any_element()
    }
}

/// The colours for the bar about updates.
fn update_look(cx: &App) -> update_bar::Look {
    let theme = cx.theme();
    update_bar::Look {
        background: theme.background,
        border: theme.border,
        text: theme.foreground,
        accent: theme.primary,
        accent_text: theme.primary_foreground,
        hover: theme.muted,
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = update_look(cx);
        self.updates.update(cx, |bar, _| bar.set_look(look));
        let theme = cx.theme();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(div().flex_1().min_h_0().child(self.render_screen(window, cx)))
            .child(self.requests.clone())
            .child(self.updates.clone())
    }
}

/// Does `run` for a key wherever the focus is, and also when nothing has it. An open dialog comes first.
fn on_key<A: Action>(
    window: &Window,
    cx: &mut Context<Workspace>,
    run: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    let (window, workspace) = (window.window_handle(), cx.entity().downgrade());
    App::on_action(cx, move |_: &A, cx| {
        let workspace = workspace.clone();
        // The window is busy with the key press until this returns.
        cx.defer(move |cx| {
            _ = window.update(cx, |_, window, cx| {
                if !window.has_active_dialog(cx) {
                    _ = workspace.update(cx, |workspace, cx| run(workspace, window, cx));
                }
            });
        });
    });
}

/// Quitting asks for unsaved rows too.
fn on_quit(window: &Window, cx: &mut Context<Workspace>) {
    let (window, workspace) = (window.window_handle(), cx.weak_entity());
    App::on_action(cx, move |_: &Quit, cx| {
        let workspace = workspace.clone();
        // The window is busy with the key press until this returns.
        cx.defer(move |cx| {
            let asked = window.update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| workspace.leave(window, cx, |_, _, cx| cx.quit()))
            });
            if !matches!(asked, Ok(Ok(()))) {
                cx.quit();
            }
        });
    });
}

/// Such as "Practice" or "Production". None for a connection that nobody marked.
pub fn environment_tag(connection: &Connection, cx: &App) -> Option<impl IntoElement + use<>> {
    let is_marked = connection.environment.is_some() || practice::path_of(&connection.url).is_some();
    let muted = cx.theme().muted_foreground;
    is_marked.then(|| div().px_2().text_xs().text_color(muted).child(tr!(connection.environment_label())))
}
