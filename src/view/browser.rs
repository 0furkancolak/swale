//! One connection: the sidebar with its databases on the left, the chosen table or a page on the right.
//!
//! The current database is the one of the row or tab chosen last. New queries and pages go there. The right side is
//! the workbench: it asks for a connection when a tab needs one, and the tree follows the tab in front.

use std::{
    collections::{BTreeMap, HashMap},
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    assets::IconName,
    base::{
        TreeEvent, TreeState,
        actions::{Confirm, SelectDown, SelectLeft, SelectRight, SelectUp},
    },
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        kbd::Kbd,
        list::ListItem,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        tree::tree,
        v_flex,
    },
    *,
};

use super::{
    admin::can_manage,
    approval,
    connection_switch::ConnectionSwitch,
    databases::{ColumnList, Contents, Database, FirstOpened, Login, ObjectList, Opened, Progress},
    diagram,
    format::group_thousands,
    frame::{frame, search_on_top, toggle, window_buttons_space},
    keys::{OpenActivity, OpenDiagram, OpenHealth, OpenOverview, OpenTreeRow, TREE_CONTEXT},
    overview::Known,
    pages::{
        Pages, Reloads, activity_page, changes_page, health_page, load_page_again, manage_page,
        overview_page, slow_queries_page, transfer_page,
    },
    palette::OpenPalette,
    settings::open_settings,
    sidebar::{
        Node, ROW_HEIGHT, Row, Toggled, database_row, folders_around, is_view, object_row, objects_row,
        outline, relation_row, render_row,
    },
    structure::Subject,
    transfer::can_transfer,
    workbench::{DataChanged, NewQuery, ServerNeeded, Side, TabShown, Workbench, tab_row},
};
use crate::{
    activity, connection_url,
    db::{
        Relation, Server,
        details::{self, SystemObjects, TableSize},
    },
    guard::Place,
    runtime, slow, theme,
    workbench::session::SavedTree,
};

/// Each takes memory here and a slot on the server. The ones used the longest ago close first, and open again
/// when they are needed.
const MAX_CONNECTIONS: usize = 4;

/// On the overview, for an engine that does not tell sizes.
const LARGEST_TABLES: usize = 6;

/// The connection broke, and only connecting again helps.
pub struct ConnectionLost;

/// The pages about a whole database. The menu beside the search field and the quick search list them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Overview,
    Query,
    Diagram,
    Health,
    Changes,
    Activity,
    SlowQueries,
    Manage,
    Transfer,
}

impl Tool {
    const ALL: [Self; 9] = [
        Self::Overview,
        Self::Query,
        Self::Diagram,
        Self::Health,
        Self::Changes,
        Self::Activity,
        Self::SlowQueries,
        Self::Manage,
        Self::Transfer,
    ];

    pub fn label(self) -> String {
        match self {
            Self::Overview => tr!("Overview"),
            Self::Query => tr!("New query"),
            Self::Diagram => tr!("Diagram"),
            Self::Health => tr!("Health"),
            Self::Changes => tr!("Changes"),
            Self::Activity => tr!("Activity"),
            Self::SlowQueries => tr!("Slow queries"),
            Self::Manage => tr!("Manage"),
            Self::Transfer => tr!("Import and backup"),
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Overview => IconName::LayoutDashboard,
            Self::Query => IconName::Terminal,
            Self::Diagram => IconName::Workflow,
            Self::Health => IconName::HeartPulse,
            Self::Changes => IconName::RotateCcwClock,
            Self::Activity => IconName::Activity,
            Self::SlowQueries => IconName::Clock,
            Self::Manage => IconName::Settings2,
            Self::Transfer => IconName::ArrowLeftRight,
        }
    }
}

pub struct Browser {
    login: Login,
    /// Shared by all its databases.
    place: Place,
    switch: Entity<ConnectionSwitch>,
    databases: Vec<Database>,
    /// The name of the current database.
    current: String,
    use_count: usize,
    /// What was typed while the tree had the focus. It leaves only the names that contain it.
    narrowing: String,
    tree: Entity<TreeState>,
    /// What each row of the tree stands for.
    rows: Rc<HashMap<SharedString, Row>>,
    toggled: Toggled,
    selected_row: Option<SharedString>,
    /// An arrow key is about to move in the tree, which opens nothing by itself.
    moves_by_key: bool,
    /// An arrow key is about to open or close the columns of a table. A click on its row opens the table.
    toggles_by_key: bool,
    /// The chosen row was only moved to, not opened.
    is_only_marked: bool,
    hides_tree: bool,
    workbench: Entity<Workbench>,
    pages: Entity<Pages>,
    reloading: Option<Task<()>>,
    _subscriptions: [Subscription; 6],
}

impl Browser {
    pub fn new(
        first: FirstOpened,
        place: Place,
        switch: Entity<ConnectionSwitch>,
        workbench: Entity<Workbench>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let tree = cx.new(|cx| TreeState::new(cx));
        let this = cx.weak_entity();
        let pages = cx.new(|_| Pages::new(this, workbench.clone()));
        let subscriptions = [
            cx.subscribe_in(&tree, window, Self::on_tree_event),
            cx.observe_in(&tree, window, |browser, _, window, cx| {
                browser.follow_selection(window, cx);
                browser.note_tree(cx);
            }),
            cx.subscribe_in(&workbench, window, |browser, _, ServerNeeded(database), window, cx| {
                browser.serve(database, window, cx);
            }),
            cx.subscribe(&workbench, |browser, _, shown: &TabShown, cx| browser.follow_tab(shown, cx)),
            cx.subscribe_in(&workbench, window, |browser, _, DataChanged(database), window, cx| {
                browser.reload_database(database, window, cx);
            }),
            // The button of the pages menu shows whether something was found.
            cx.observe(&pages, |_, _, cx| cx.notify()),
        ];
        let saved_tree = workbench.read(cx).tree().clone();
        let mut databases: Vec<_> = first.databases.into_iter().map(Database::new).collect();
        mark_empty(&mut databases, &first.empty_databases, &first.database);
        if !databases.iter().any(|database| database.name == first.database) {
            // A server may leave the open database out of its list.
            databases.insert(0, Database::new(first.database.clone()));
        }
        let first_row = database_row(&first.database);
        let toggled = toggled_again(&saved_tree, &databases, &first_row);
        let mut browser = Self {
            login: first.login,
            place,
            switch,
            databases,
            current: first.database.clone(),
            use_count: 0,
            narrowing: String::new(),
            tree,
            rows: Rc::default(),
            toggled,
            selected_row: Some(first_row.clone()),
            moves_by_key: false,
            toggles_by_key: false,
            is_only_marked: false,
            hides_tree: false,
            workbench,
            pages,
            reloading: None,
            _subscriptions: subscriptions,
        };
        browser.workbench.update(cx, |workbench, cx| workbench.set_home(first.database.clone(), cx));
        browser.keep_opened(&first.database, first.opened, window, cx);
        browser.load_open_folders(cx);
        browser.refresh_tree(cx);
        browser.tree.update(cx, |tree, _| match saved_tree.first_visible_row {
            // The open database may be far down the list.
            0 => {
                if let Some(index) = tree.index_of(&first_row) {
                    tree.scroll_to_item(index, ScrollStrategy::Top);
                }
            }
            row => tree.scroll_to_item(row, ScrollStrategy::Top),
        });
        // The tabs were there first, and what they need goes to this browser once it exists.
        cx.defer_in(window, Self::land);
        browser
    }

    /// Goes on with the tabs of the last time, or opens the only table there is, or else the overview.
    fn land(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A form that was opened in the meantime keeps the focus.
        let used = if window.has_active_dialog(cx) { window.focused(cx) } else { None };
        let has_tabs = self.workbench.read(cx).tab_count() > 0;
        let contents = self.database(&self.current).and_then(|database| database.contents.as_ref());
        let only_table = match contents.map(|contents| contents.relations.as_slice()) {
            Some([only]) if !has_tabs => Some(only.clone()),
            _ => None,
        };
        if let Some(only_table) = only_table {
            self.open_row(&relation_row(&self.current, &only_table), window, cx);
        }
        let pages = self.pages.clone();
        self.workbench.update(cx, |workbench, cx| {
            workbench.set_first_page(overview_page(&pages, workbench.history()), window, cx);
            if has_tabs {
                workbench.start(window, cx);
            }
        });
        if let Some(used) = used {
            used.focus(window, cx);
        }
    }

    /// Rows loaded so far, or None while no table is open. For tests.
    pub fn loaded_rows(&self, cx: &App) -> Option<usize> {
        self.workbench.read(cx).current_table()?.read(cx).loaded_rows(cx)
    }

    pub fn workbench(&self) -> &Entity<Workbench> {
        &self.workbench
    }

    /// Empty when the engine has only one.
    pub fn current_database(&self) -> &str {
        &self.current
    }

    /// Every table and view of the databases that were opened, each with the name of its database.
    pub fn relations(&self) -> impl Iterator<Item = (&str, &Relation)> {
        self.databases.iter().flat_map(|database| {
            let relations = database.contents.iter().flat_map(|contents| &contents.relations);
            relations.map(|relation| (database.name.as_str(), relation))
        })
    }

    /// Opens a table or view as a click on its row does, and shows that row.
    pub fn open_relation(
        &mut self,
        database: &str,
        relation: &Relation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for folder in folders_around(database, relation) {
            self.toggled.insert(folder, true);
        }
        self.narrowing.clear();
        self.refresh_tree(cx);
        let row_id = relation_row(database, relation);
        self.open_row(&row_id, window, cx);
        self.tree.update(cx, |tree, _| {
            if let Some(index) = tree.index_of(&row_id) {
                tree.scroll_to_item(index, ScrollStrategy::Center);
            }
        });
    }

    /// From a page that knows only the name.
    pub fn open_named(
        &mut self,
        database: &str,
        schema: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let contents = self.database(database).and_then(|database| database.contents.as_ref());
        let relations = contents.map(|contents| contents.relations.as_slice()).unwrap_or_default();
        let found = relations.iter().find(|relation| relation.schema == schema && relation.name == name);
        if let Some(relation) = found.cloned() {
            self.open_relation(database, &relation, window, cx);
        }
    }

    // Databases

    fn database(&self, name: &str) -> Option<&Database> {
        self.databases.iter().find(|database| database.name == name)
    }

    fn database_mut(&mut self, name: &str) -> Option<&mut Database> {
        self.databases.iter_mut().find(|database| database.name == name)
    }

    fn connected_server(&self, name: &str) -> Option<Arc<Server>> {
        self.database(name)?.connected_server()
    }

    fn connect(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let login = self.login.clone();
        let Some(database) = self.database_mut(name) else { return };
        if matches!(database.progress, Progress::Connecting { .. }) {
            return;
        }
        let name = name.to_owned();
        let opened = runtime::spawn(cx, {
            let name = name.clone();
            async move { login.open(&name).await }
        });
        let task = cx.spawn_in(window, async move |browser, cx| {
            let opened = opened.await;
            _ = browser.update_in(cx, |browser, window, cx| {
                browser.finish_connecting(&name, opened, window, cx);
            });
        });
        database.progress = Progress::Connecting { _task: task };
        self.refresh_tree(cx);
    }

    fn finish_connecting(
        &mut self,
        name: &str,
        opened: anyhow::Result<Opened>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(database) = self.database_mut(name) else { return };
        database.progress = Progress::Idle;
        match opened {
            Ok(opened) => {
                self.keep_opened(name, opened, window, cx);
                self.mark_used(name);
                self.close_unused(cx);
                self.load_open_folders(cx);
            }
            Err(error) => {
                let error = format!("{error:#}");
                database.progress = Progress::Failed(error.clone());
                // Shows the reason and the way to try again under the database.
                self.toggled.insert(database_row(name), true);
                self.workbench.update(cx, |workbench, cx| workbench.connection_failed(name, &error, cx));
            }
        }
        self.refresh_tree(cx);
    }

    /// Every connection comes by here, before anything can be read or changed on it.
    fn keep_opened(&mut self, name: &str, opened: Opened, window: &mut Window, cx: &mut Context<Self>) {
        let Opened { server, answers_in, contents } = opened;
        approval::opened(&server, self.place.of_database(name.to_owned()), cx);
        let Some(database) = self.database_mut(name) else { return };
        database.server = Some(server);
        database.answers_in = answers_in;
        database.contents = Some(contents);
        self.serve(name, window, cx);
    }

    /// Gives the tabs of this database what they wait for.
    fn serve(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.connected_server(name) else {
            if self.database(name).is_none() {
                self.workbench.update(cx, |workbench, cx| workbench.database_is_gone(name, window, cx));
            } else {
                self.connect(name, window, cx);
            }
            return;
        };
        self.tell_pages(name, &server, cx);
        let contents = self.database(name).and_then(|database| database.contents.as_ref());
        let relations = contents.map(|contents| contents.relations.as_slice()).unwrap_or_default();
        self.workbench.update(cx, |workbench, cx| {
            workbench.connected(name, &server, relations, window, cx);
        });
    }

    fn tell_pages(&self, name: &str, server: &Arc<Server>, cx: &mut Context<Self>) {
        let known = self.known_about(name);
        self.pages.update(cx, |pages, cx| pages.learn(name, server, known, cx));
    }

    /// The tree shows where the tab in front belongs.
    fn follow_tab(&mut self, shown: &TabShown, cx: &mut Context<Self>) {
        let database = &shown.database;
        self.make_current(database, cx);
        self.selected_row = Some(match &shown.subject {
            Some(Subject::Relation(relation)) => relation_row(database, relation),
            Some(Subject::Object(object)) => object_row(database, object),
            None => database_row(database),
        });
        self.is_only_marked = false;
        self.refresh_tree(cx);
    }

    fn mark_used(&mut self, name: &str) {
        self.use_count += 1;
        let use_count = self.use_count;
        if let Some(database) = self.database_mut(name) {
            database.last_use = use_count;
        }
    }

    /// The names in a closed database stay in the tree.
    fn close_unused(&mut self, cx: &App) {
        let workbench = self.workbench.read(cx);
        let connection_count = self.databases.iter().filter(|database| database.server.is_some()).count();
        let current = self.current.clone();
        let mut unused: Vec<&mut Database> = self
            .databases
            .iter_mut()
            .filter(|database| {
                let is_free = database.server.as_ref().is_some_and(|server| !workbench.uses(server));
                is_free && database.name != current
            })
            .collect();
        unused.sort_by_key(|database| database.last_use);
        for database in unused.into_iter().take(connection_count.saturating_sub(MAX_CONNECTIONS)) {
            database.server = None;
        }
    }

    /// New queries and pages go here. What is open stays open.
    fn make_current(&mut self, name: &str, cx: &mut Context<Self>) {
        self.mark_used(name);
        if self.current != name {
            self.current = name.to_owned();
            self.workbench.update(cx, |workbench, cx| workbench.set_home(name.to_owned(), cx));
            cx.notify();
        }
    }

    /// Lists what is in the current database again.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_database(&self.current.clone(), window, cx);
    }

    /// Lists the databases again too. What is open stays as it is.
    fn reload_database(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.connected_server(name) else {
            self.connect(name, window, cx);
            return;
        };
        let shows_system = self.shows_system(name);
        let read = runtime::spawn(cx, async move {
            let databases = server.databases().await?;
            let empty = server.empty_databases().await.unwrap_or_default();
            let mut contents = Contents::read(&server).await?;
            if shows_system {
                contents.system = Some(details::system_objects(&server).await?);
            }
            Ok((databases, empty, contents))
        });
        let name = name.to_owned();
        self.reloading = Some(cx.spawn_in(window, async move |browser, cx| {
            let read = read.await;
            _ = browser.update_in(cx, |browser, window, cx| match read {
                Ok((databases, empty, contents)) => {
                    browser.finish_reloading(&name, databases, &empty, contents, cx);
                }
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        }));
    }

    fn finish_reloading(
        &mut self,
        name: &str,
        listed: Vec<String>,
        empty: &[String],
        contents: Contents,
        cx: &mut Context<Self>,
    ) {
        if let Some(database) = self.database_mut(name) {
            database.contents = Some(contents);
        }
        let mut known = std::mem::take(&mut self.databases);
        // The one that was just read exists, whether the server lists it or not.
        known.retain(|database| {
            listed.contains(&database.name) || database.name == name || database.name == self.current
        });
        for new_name in listed {
            if !known.iter().any(|database| database.name == new_name) {
                known.push(Database::new(new_name));
            }
        }
        // As numbers where they are numbers, so 10 comes after 9.
        known.sort_by_cached_key(|database| (database.name.parse::<u64>().ok(), database.name.clone()));
        mark_empty(&mut known, empty, &self.current);
        self.databases = known;
        if let Some(server) = self.connected_server(name) {
            self.tell_pages(name, &server, cx);
        }
        self.workbench.update(cx, |workbench, cx| workbench.read_schema_again(name, cx));
        self.load_open_folders(cx);
        self.refresh_tree(cx);
    }

    /// Lists what is in every open folder that was not read yet: columns, functions, sequences and types.
    fn load_open_folders(&mut self, cx: &mut Context<Self>) {
        self.load_open_columns(cx);
        let mut missing = Vec::new();
        for database in &self.databases {
            let Some(contents) = &database.contents else { continue };
            for count in contents.object_counts.iter().flatten() {
                let row_id = objects_row(&database.name, &count.schema, count.kind);
                let is_open = self.toggled.get(&row_id).copied().unwrap_or(false);
                let key = (count.schema.clone(), count.kind);
                if is_open && !contents.objects.contains_key(&key) {
                    missing.push((database.name.clone(), key));
                }
            }
        }
        for (name, key) in missing {
            // Connecting ends with another call of this.
            let Some(server) = self.connected_server(&name) else { continue };
            let (schema, kind) = key.clone();
            let listed =
                runtime::spawn(cx, async move { details::list_objects(&server, &schema, kind).await });
            let task = cx.spawn({
                let (name, key) = (name.clone(), key.clone());
                async move |browser, cx| {
                    let listed = listed.await;
                    _ = browser.update(cx, |browser: &mut Self, cx| {
                        let list = match listed {
                            Ok(objects) => ObjectList::Loaded(objects),
                            Err(error) => ObjectList::Failed(format!("{error:#}")),
                        };
                        browser.set_objects(&name, key, list);
                        browser.refresh_tree(cx);
                    });
                }
            });
            self.set_objects(&name, key, ObjectList::Loading { _task: task });
        }
    }

    fn set_objects(&mut self, name: &str, key: (String, details::ObjectKind), list: ObjectList) {
        if let Some(contents) = self.database_mut(name).and_then(|database| database.contents.as_mut()) {
            contents.objects.insert(key, list);
        }
    }

    fn load_open_columns(&mut self, cx: &mut Context<Self>) {
        let mut missing = Vec::new();
        for database in &self.databases {
            let Some(contents) = &database.contents else { continue };
            let system = contents.system.iter().flat_map(|system| &system.relations);
            for relation in contents.relations.iter().chain(system) {
                let row_id = relation_row(&database.name, relation);
                let is_open = self.toggled.get(&row_id).copied().unwrap_or(false);
                if is_open && !contents.columns.contains_key(&relation.id) {
                    missing.push((database.name.clone(), relation.clone()));
                }
            }
        }
        for (name, relation) in missing {
            // Connecting ends with another call of this.
            let Some(server) = self.connected_server(&name) else { continue };
            let relation_id = relation.id.clone();
            let read = runtime::spawn(cx, async move { server.open_table(relation).await });
            let task = cx.spawn({
                let (name, relation_id) = (name.clone(), relation_id.clone());
                async move |browser, cx| {
                    let list = match read.await {
                        Ok(table) => ColumnList::Loaded(Box::new(table)),
                        Err(error) => ColumnList::Failed(format!("{error:#}")),
                    };
                    _ = browser.update(cx, |browser: &mut Self, cx| {
                        browser.set_columns(&name, relation_id, list);
                        browser.refresh_tree(cx);
                    });
                }
            });
            self.set_columns(&name, relation_id, ColumnList::Loading { _task: task });
        }
    }

    fn set_columns(&mut self, name: &str, relation_id: String, list: ColumnList) {
        if let Some(contents) = self.database_mut(name).and_then(|database| database.contents.as_mut()) {
            contents.columns.insert(relation_id, list);
        }
    }

    fn shows_system(&self, name: &str) -> bool {
        let contents = self.database(name).and_then(|database| database.contents.as_ref());
        contents.is_some_and(|contents| contents.system.is_some())
    }

    /// Of the current database. They cost a query, so they are read each time they are asked for.
    fn toggle_system_objects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.current.clone();
        if self.shows_system(&name) {
            self.set_system_objects(&name, None);
            self.refresh_tree(cx);
            return;
        }
        let Some(server) = self.connected_server(&name) else { return };
        let read = runtime::spawn(cx, async move { details::system_objects(&server).await });
        self.reloading = Some(cx.spawn_in(window, async move |browser, cx| {
            let read = read.await;
            _ = browser.update_in(cx, |browser, window, cx| match read {
                Ok(system) => {
                    browser.set_system_objects(&name, Some(system));
                    browser.refresh_tree(cx);
                }
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        }));
    }

    fn set_system_objects(&mut self, name: &str, system: Option<SystemObjects>) {
        if let Some(contents) = self.database_mut(name).and_then(|database| database.contents.as_mut()) {
            contents.system = system;
        }
    }

    // Tree

    fn refresh_tree(&mut self, cx: &mut Context<Self>) {
        let outline = outline(&self.databases, &self.narrowing, &self.toggled);
        self.rows = Rc::new(outline.rows);
        let selected_row = self.selected_row.clone();
        self.tree.update(cx, |tree, cx| {
            tree.set_items(outline.items, cx);
            let selected_index = selected_row.and_then(|row_id| tree.index_of(&row_id));
            tree.set_selected_index(selected_index, cx);
        });
        cx.notify();
    }

    /// Writes down which branches are open and how far the tree is scrolled, for the next start.
    fn note_tree(&mut self, cx: &mut Context<Self>) {
        let first_visible_row = {
            let scroll = self.tree.read(cx).scroll_handle().0.borrow();
            // Before it is first drawn it knows nothing, and the last start knows better.
            scroll.last_item_size.map(|_| (-scroll.base_handle.offset().y / ROW_HEIGHT) as usize)
        };
        let toggled: BTreeMap<String, bool> =
            self.toggled.iter().map(|(row_id, is_open)| (row_id.to_string(), *is_open)).collect();
        self.workbench.update(cx, |workbench, cx| {
            let first_visible_row = first_visible_row.unwrap_or(workbench.tree().first_visible_row);
            workbench.set_tree(SavedTree { toggled, first_visible_row }, cx);
        });
    }

    fn selected(&self) -> Option<&Row> {
        self.rows.get(self.selected_row.as_ref()?)
    }

    fn on_tree_event(
        &mut self,
        _: &Entity<TreeState>,
        event: &TreeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The click that opened the folder also chose it, and drawing the tree again would forget that.
        self.follow_selection(window, cx);
        let (row_id, is_open) = match event {
            TreeEvent::Expanded(row_id) => (row_id, true),
            TreeEvent::Collapsed(row_id) => (row_id, false),
        };
        let is_table = matches!(self.rows.get(row_id), Some(Row { node: Node::Relation(_), .. }));
        let toggles_by_key = std::mem::take(&mut self.toggles_by_key);
        let is_wanted = if is_table { toggles_by_key } else { self.narrowing.is_empty() };
        if is_wanted {
            self.toggle_folder(row_id.clone(), is_open, window, cx);
        } else {
            // The tree has moved already: a click on a table opens it and not its columns, and what was typed
            // keeps every other folder open.
            self.refresh_tree(cx);
        }
    }

    fn toggle_folder(
        &mut self,
        row_id: SharedString,
        is_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = self.rows.get(&row_id).cloned();
        self.toggled.insert(row_id, is_open);
        if is_open && let Some(Row { database, node }) = row {
            let needs_connection =
                matches!(node, Node::Database { .. } | Node::Objects { .. } | Node::Relation(_));
            if needs_connection && self.connected_server(&database).is_none() {
                self.connect(&database, window, cx);
            }
            self.load_open_folders(cx);
        }
        self.refresh_tree(cx);
    }

    /// Opens what was just clicked, and marks what an arrow key moved to.
    fn follow_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row_id) = self.tree.read(cx).selected_item().map(|item| item.id.clone()) else { return };
        if self.selected_row.as_ref() != Some(&row_id) {
            self.selected_row = Some(row_id);
            self.is_only_marked = std::mem::take(&mut self.moves_by_key);
            if !self.is_only_marked {
                self.open_selected(window, cx);
            }
        }
    }

    /// A click on a row that was only marked opens it, though it is the chosen one already.
    fn on_tree_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.moves_by_key = false;
        self.toggles_by_key = false;
        if self.is_only_marked && event.button == MouseButton::Left {
            self.selected_row = None;
        }
    }

    fn on_open_tree_row(&mut self, _: &OpenTreeRow, window: &mut Window, cx: &mut Context<Self>) {
        let is_table = matches!(self.selected(), Some(Row { node: Node::Relation(_), .. }));
        self.open_selected(window, cx);
        if !is_table {
            // Opens or closes a folder.
            window.dispatch_action(Box::new(Confirm { secondary: false }), cx);
        }
    }

    /// The arrow closes an open folder by itself. Anywhere else it goes to the folder around the row.
    fn on_tree_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.toggles_by_key = true;
        let tree = self.tree.read(cx);
        let Some(entry) = tree.selected_entry().filter(|entry| !entry.is_expanded()) else { return };
        let depth = entry.depth();
        let above = (0..tree.selected_index().unwrap_or_default()).rev();
        let is_around = |index: &usize| tree.entry(*index).is_some_and(|entry| entry.depth() < depth);
        if let Some(index) = above.into_iter().find(is_around) {
            cx.stop_propagation();
            self.mark_row(index, cx);
        }
    }

    /// What is typed leaves only the names that contain it, and marks the best of them. Escape shows all again.
    fn on_tree_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.platform || modifiers.control || modifiers.alt {
            return;
        }
        match (keystroke.key.as_str(), &keystroke.key_char) {
            ("escape", _) if !self.narrowing.is_empty() => self.narrowing.clear(),
            ("backspace", _) if !self.narrowing.is_empty() => _ = self.narrowing.pop(),
            (_, Some(typed)) if !typed.is_empty() && !typed.contains(char::is_control) => {
                // A space at the start would look as if nothing had been typed.
                if self.narrowing.is_empty() && typed.trim().is_empty() {
                    return;
                }
                self.narrowing.push_str(typed);
            }
            _ => return,
        }
        cx.stop_propagation();
        self.refresh_tree(cx);
        if !self.narrowing.is_empty() {
            self.mark_best_match(cx);
        }
    }

    /// The first name that begins with what was typed, or else the first one that contains it.
    fn mark_best_match(&mut self, cx: &mut Context<Self>) {
        let wanted = self.narrowing.trim().to_lowercase();
        let tree = self.tree.read(cx);
        let mut best = None;
        for index in 0.. {
            let Some(entry) = tree.entry(index) else { break };
            let node = self.rows.get(&entry.item().id).map(|row| &row.node);
            if !matches!(node, Some(Node::Relation(_) | Node::Object(_))) {
                continue;
            }
            if entry.item().label.to_lowercase().starts_with(&wanted) {
                best = Some(index);
                break;
            }
            best = best.or(Some(index));
        }
        if let Some(index) = best {
            self.mark_row(index, cx);
        }
    }

    fn mark_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.moves_by_key = true;
        self.tree.update(cx, |tree, cx| {
            tree.set_selected_index(Some(index), cx);
            tree.scroll_to_item(index, ScrollStrategy::Center);
        });
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_only_marked = false;
        let Some(Row { database, node }) = self.selected().cloned() else { return };
        if let Node::Failure { .. } = node {
            self.try_again(&database, window, cx);
            return;
        }
        self.make_current(&database, cx);
        let tree_has_focus = self.tree.focus_handle(cx).is_focused(window);
        // The tab asks for the connection when there is none.
        self.workbench.update(cx, |workbench, cx| match node {
            Node::Relation(relation) => workbench.open_table(&database, relation, window, cx),
            Node::Object(object) => workbench.open_object(&database, object, window, cx),
            _ => {}
        });
        // Whoever goes through the tree with the keys stays in it.
        if tree_has_focus {
            self.tree.update(cx, |tree, cx| tree.focus(window, cx));
        }
    }

    fn try_again(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        // The row that was chosen is about to go.
        self.selected_row = Some(database_row(name));
        if self.connected_server(name).is_none() {
            self.connect(name, window, cx);
        } else {
            self.reload_database(name, window, cx);
        }
    }

    // Right side

    /// The pages that work with this engine.
    pub fn tools(&self) -> Vec<Tool> {
        let engine =
            connection_url::parse(&self.login.connection.url).map(|parsed| parsed.url.product.engine());
        let works = |tool: &Tool| match tool {
            Tool::Activity => engine.is_some_and(activity::is_available),
            Tool::SlowQueries => engine.is_some_and(slow::is_available),
            Tool::Diagram => engine.is_some_and(|engine| engine.speaks_sql()),
            Tool::Manage => engine.is_some_and(can_manage),
            Tool::Transfer => engine.is_some_and(can_transfer),
            Tool::Overview | Tool::Query | Tool::Health | Tool::Changes => true,
        };
        Tool::ALL.into_iter().filter(works).collect()
    }

    pub fn open_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        // The keys work everywhere.
        if !self.tools().contains(&tool) {
            return;
        }
        let (database, pages) = (self.current.clone(), self.pages.clone());
        self.workbench.update(cx, |workbench, cx| match tool {
            Tool::Overview => {
                let page = overview_page(&pages, workbench.history());
                workbench.open_tool(&database, page, window, cx);
            }
            Tool::Query => workbench.new_query(&database, window, cx),
            Tool::Diagram => {
                // Names the saved positions of the tables.
                let place = format!("{}/{database}", self.login.connection.id);
                let (changed, lost) = (cx.weak_entity(), cx.weak_entity());
                let (changed_in, lost_in) = (database.clone(), database.clone());
                let page = diagram::page(
                    place,
                    move |_, cx| {
                        _ = changed.update(cx, |_, cx| cx.emit(DataChanged(changed_in.clone())));
                    },
                    move |cx| _ = lost.update(cx, |workbench, cx| workbench.lose_connection(&lost_in, cx)),
                );
                workbench.open_tool(&database, page, window, cx);
            }
            Tool::Health => workbench.open_tool(&database, health_page(&pages), window, cx),
            Tool::Activity => workbench.open_tool(&database, activity_page(&pages), window, cx),
            Tool::SlowQueries => workbench.open_tool(&database, slow_queries_page(&pages), window, cx),
            Tool::Changes => {
                workbench.open_tool(&database, changes_page(&pages), window, cx);
                // A tab that was open already does not know what changed since.
                workbench.make_tool_again(window, cx);
            }
            Tool::Manage => workbench.open_tool(&database, manage_page(&pages), window, cx),
            Tool::Transfer => {
                workbench.open_tool(&database, transfer_page(&pages), window, cx);
            }
        });
    }

    /// A page that is open already stays as it is, because something may still run in it.
    pub fn open_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_backup = self.tools().contains(&Tool::Transfer);
        if has_backup {
            self.pages.update(cx, |pages, _| pages.backup_first = true);
            self.open_tool(Tool::Transfer, window, cx);
            // Not used up when the page was there before.
            self.pages.update(cx, |pages, _| pages.backup_first = false);
        }
    }

    /// Shows the changes, and the review that takes this one back.
    pub fn undo_change(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let (database, pages) = (self.current.clone(), self.pages.clone());
        self.workbench.update(cx, |workbench, cx| {
            workbench.open_tool(&database, changes_page(&pages), window, cx);
            pages.update(cx, |pages, _| pages.undo_first = Some(id));
            workbench.make_tool_again(window, cx);
        });
    }

    /// Open tables still show the rows from before.
    pub fn rows_went_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workbench.update(cx, |workbench, cx| workbench.rest_others(cx));
        self.reload(window, cx);
    }

    fn known_about(&self, database: &str) -> Known {
        let connection = &self.login.connection;
        let relations: Vec<&Relation> =
            self.relations().filter(|(of, _)| *of == database).map(|(_, relation)| relation).collect();
        let view_count = relations.iter().filter(|relation| is_view(relation.kind)).count();
        let mut largest: Vec<TableSize> = relations
            .iter()
            .filter(|relation| relation.estimated_rows.is_some_and(|rows| rows > 0))
            .map(|relation| TableSize {
                schema: relation.schema.clone(),
                name: relation.name.clone(),
                rows: relation.estimated_rows,
                bytes: None,
            })
            .collect();
        largest.sort_by_key(|table| std::cmp::Reverse(table.rows));
        largest.truncate(LARGEST_TABLES);
        let title = if database.is_empty() { &connection.name } else { database };
        let product = connection_url::parse(&connection.url).map(|parsed| parsed.url.product.label());
        Known {
            title: title.to_owned().into(),
            product: product.unwrap_or_default().into(),
            table_count: relations.len() - view_count,
            view_count,
            largest_tables: largest,
        }
    }

    /// Loads again what the right side shows, or the names on the left when it shows nothing of its own.
    pub fn reload_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_done = self.workbench.update(cx, |workbench, cx| workbench.reload_current(window, cx));
        if is_done {
            return;
        }
        match load_page_again(&self.pages, &self.workbench, window, cx) {
            Reloads::Page => {}
            Reloads::PageAndTree | Reloads::Nothing => self.reload(window, cx),
        }
    }

    // Moving with the keyboard

    pub fn toggle_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hides_tree = !self.hides_tree;
        if self.hides_tree {
            self.focus_page(window, cx);
        }
        cx.notify();
    }

    pub fn focus_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hides_tree = false;
        self.tree.update(cx, |tree, cx| tree.focus(window, cx));
        cx.notify();
    }

    fn focus_page(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.workbench.update(cx, |workbench, cx| workbench.focus_current(window, cx));
    }

    pub fn switch_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workbench.focus_handle(cx).contains_focused(window, cx) {
            self.focus_tree(window, cx);
        } else {
            self.focus_page(window, cx);
        }
    }

    // Row menu

    fn build_row_menu(&self, row_id: SharedString, menu: PopupMenu, cx: &mut Context<Self>) -> PopupMenu {
        let Some(Row { database, node }) = self.rows.get(&row_id).cloned() else { return menu };
        let browser = cx.entity().downgrade();
        let item = |label: String, action: fn(&mut Self, &SharedString, &mut Window, &mut Context<Self>)| {
            let (browser, row_id) = (browser.clone(), row_id.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                _ = browser.update(cx, |browser, cx| action(browser, &row_id, window, cx));
            })
        };
        let copy = |label: String, text: String| {
            PopupMenuItem::new(label)
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
        };
        let engine = self.database(&database).and_then(|database| database.server.as_ref());
        let engine = engine.map(|server| server.engine());
        let menu = match &node {
            Node::Failure { error } => return menu.item(copy(tr!("Copy error"), error.to_string())),
            Node::Hint => return menu,
            Node::Column { .. } => {
                let name = row_id.rsplit('\u{1f}').next().unwrap_or_default();
                return menu.item(copy(tr!("Copy name"), name.to_owned()));
            }
            Node::Relation(relation) => {
                let mut menu = menu.item(item(tr!("Open"), |browser, row_id, window, cx| {
                    browser.open_side(row_id, Side::Data, window, cx);
                }));
                let select = engine.and_then(|engine| details::select_statement(engine, relation));
                let has_structure = engine.is_some_and(details::has_structure);
                let has_statement = engine.is_some_and(details::has_statement);
                let is_open = self.toggled.get(&row_id).copied().unwrap_or(false);
                menu = menu.item(item(
                    if is_open { tr!("Hide columns") } else { tr!("Show columns") },
                    |browser, row_id, window, cx| browser.toggle_columns(row_id, window, cx),
                ));
                if has_structure {
                    menu = menu.item(item(tr!("Open structure"), |browser, row_id, window, cx| {
                        browser.open_side(row_id, Side::Structure, window, cx);
                    }));
                }
                menu = menu.separator().item(copy(tr!("Copy name"), relation.name.clone()));
                if let Some(select) = select {
                    menu = menu.item(copy(tr!("Copy SELECT"), select));
                }
                if has_statement { menu.item(item(tr!("Copy DDL"), Self::copy_ddl)) } else { menu }
            }
            Node::Object(object) => menu
                .item(item(tr!("Open"), |browser, row_id, window, cx| {
                    browser.open_row(row_id, window, cx);
                }))
                .separator()
                .item(copy(tr!("Copy name"), object.name.clone()))
                .item(item(tr!("Copy DDL"), Self::copy_ddl)),
            Node::Database { .. } => menu.item(copy(tr!("Copy name"), database.clone())),
            Node::Schema { name } => menu.item(copy(tr!("Copy name"), name.clone())),
            Node::Objects { .. } | Node::EmptyDatabases => menu,
        };
        let is_folder = matches!(node, Node::Objects { .. } | Node::EmptyDatabases);
        let menu = if is_folder { menu } else { menu.separator() };
        menu.item(item(tr!("Reload"), |browser, row_id, window, cx| {
            if let Some(row) = browser.rows.get(row_id).cloned() {
                browser.reload_database(&row.database, window, cx);
            }
        }))
    }

    fn open_side(&mut self, row_id: &SharedString, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        self.open_row(row_id, window, cx);
        self.workbench.update(cx, |workbench, cx| workbench.show_side(side, window, cx));
    }

    fn open_row(&mut self, row_id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_row = Some(row_id.clone());
        self.open_selected(window, cx);
        self.refresh_tree(cx);
    }

    fn toggle_columns(&mut self, row_id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let is_open = self.toggled.get(row_id).copied().unwrap_or(false);
        self.toggle_folder(row_id.clone(), !is_open, window, cx);
    }

    fn copy_ddl(&mut self, row_id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Row { database, node }) = self.rows.get(row_id).cloned() else { return };
        let subject = match node {
            Node::Relation(relation) => Subject::Relation(relation),
            Node::Object(object) => Subject::Object(object),
            _ => return,
        };
        let server = self.connected_server(&database);
        let login = self.login.clone();
        let structure = runtime::spawn(cx, async move {
            let server = match server {
                Some(server) => server,
                None => login.connect(&database).await?,
            };
            subject.describe(&server).await
        });
        cx.spawn_in(window, async move |_, cx| {
            let structure = structure.await;
            _ = cx.update(|window, cx| {
                let notification = match structure {
                    Ok(structure) if structure.statement.is_empty() => {
                        Notification::info(tr!("It has no DDL"))
                    }
                    Ok(structure) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(structure.statement));
                        Notification::info(tr!("DDL copied"))
                    }
                    Err(error) => Notification::error(format!("{error:#}")),
                };
                window.push_notification(notification, cx);
            });
        })
        .detach();
    }

    // Rendering

    fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let search = self.render_search_row(window, cx).into_any_element();
        let (top, search) = match window.is_fullscreen() {
            true => (search_on_top(search), None),
            false => (window_buttons_space(window), Some(search)),
        };
        v_flex()
            .size_full()
            .px_2()
            .child(top)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .child(div().flex_1().min_w_0().child(self.switch.clone()))
                    // The switch keeps space below it.
                    .child(toggle().mb_2()),
            )
            .children(search)
            .child(self.render_heading(cx))
            .child(div().flex_1().min_h_0().child(self.render_tree(cx)))
            .child(self.render_foot(cx))
            .into_any_element()
    }

    fn render_search_row(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let key = Kbd::binding_for_action(&OpenPalette, None, window)
            .map(|key| key.appearance(false).text_xs().text_color(theme::faint()));
        let field = h_flex()
            .w_full()
            .gap_2()
            .text_sm()
            .text_color(muted)
            .child(Icon::new(IconName::Search).size_4())
            .child(div().flex_1().text_left().child(tr!("Search")))
            .children(key);
        let search = Button::new("search")
            .secondary()
            .flex_1()
            .h_7()
            .px_2()
            .accessibility_label(tr!("Search"))
            .child(field)
            .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenPalette), cx));
        h_flex().flex_shrink_0().gap_1().child(search).child(self.render_pages_menu(cx))
    }

    /// The pages about the whole database, behind one button.
    fn render_pages_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let problem_count = self.pages.read(cx).problem_count(&self.current);
        let (browser, tools) = (cx.entity().downgrade(), self.tools());
        let button = Button::new("pages")
            .secondary()
            .size_7()
            .p_0()
            .accessibility_label(tr!("Pages"))
            .child(Icon::new(IconName::Menu).size_4().text_color(cx.theme().muted_foreground))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let browser = browser.clone();
                tools.iter().copied().fold(menu.min_w(px(240.)), |menu, tool| {
                    let item = match tool {
                        Tool::Health if problem_count > 0 => PopupMenuItem::element(move |_, _| {
                            let count = div().text_xs().text_color(theme::number());
                            h_flex()
                                .gap_2()
                                .child(tr!("Health"))
                                .child(count.child(group_thousands(problem_count as u64)))
                        })
                        .accessibility_label(tr!("Health")),
                        _ => PopupMenuItem::new(tool.label()),
                    };
                    let item = match tool {
                        Tool::Overview => item.action(Box::new(OpenOverview)),
                        Tool::Query => item.action(Box::new(NewQuery)),
                        Tool::Diagram => item.action(Box::new(OpenDiagram)),
                        Tool::Health => item.action(Box::new(OpenHealth)),
                        Tool::Changes | Tool::SlowQueries | Tool::Manage | Tool::Transfer => {
                            let browser = browser.clone();
                            item.on_click(move |_, window, cx| {
                                _ = browser.update(cx, |browser, cx| browser.open_tool(tool, window, cx));
                            })
                        }
                        Tool::Activity => item.action(Box::new(OpenActivity)),
                    };
                    menu.item(item.icon(tool.icon()))
                })
            });
        let dot = (problem_count > 0).then(|| {
            div().absolute().top(px(5.)).right(px(5.)).size(px(5.)).rounded_full().bg(theme::number())
        });
        div().relative().flex_shrink_0().child(button).children(dot)
    }

    /// The name of the only database, or what was typed into the tree.
    fn render_heading(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_narrowed = !self.narrowing.is_empty();
        let engine = self.connected_server(&self.current).map(|server| server.engine());
        let title = match self.databases.as_slice() {
            _ if is_narrowed => self.narrowing.clone(),
            [only] if only.name.is_empty() => match engine.map(|engine| engine.tables_are_called().one) {
                Some("collection") => tr!("Collections"),
                Some("index") => tr!("Indexes"),
                _ => tr!("Tables"),
            },
            [only] => only.name.clone(),
            _ => tr!("Databases"),
        };
        let color = if is_narrowed { cx.theme().foreground } else { theme::faint() };
        let browser = cx.entity().downgrade();
        let menu = move |menu: PopupMenu, _: &mut Window, cx: &mut Context<PopupMenu>| {
            let Some(browser) = browser.upgrade() else { return menu };
            browser.read(cx).build_heading_menu(browser.downgrade(), menu)
        };
        let server = self.connected_server(&self.current);
        let has_system_objects = server.is_some_and(|server| details::has_system_objects(server.engine()));
        // One button for one thing: a menu only where there is more to choose than loading again.
        let button = if is_narrowed {
            let clear = Button::new("clear-narrowing").icon(IconName::X).tooltip(tr!("Show all"));
            let clear = clear.on_click(cx.listener(|browser, _, window, cx| {
                browser.narrowing.clear();
                browser.refresh_tree(cx);
                browser.focus_tree(window, cx);
            }));
            clear.ghost().xsmall().into_any_element()
        } else if has_system_objects {
            let more =
                Button::new("tree-menu").icon(IconName::Ellipsis).tooltip(tr!("More")).ghost().xsmall();
            more.text_color(theme::faint())
                .dropdown_menu_with_anchor(Anchor::TopRight, menu.clone())
                .into_any_element()
        } else {
            let again = Button::new("load-again").icon(IconName::RefreshCw).tooltip(tr!("Load again"));
            again
                .ghost()
                .xsmall()
                .text_color(theme::faint())
                .on_click(cx.listener(|browser, _, window, cx| browser.reload(window, cx)))
                .into_any_element()
        };
        h_flex()
            .id("tree-heading")
            .flex_shrink_0()
            .h_7()
            .mt_3()
            .pl_2()
            .pr_1()
            .text_xs()
            .text_color(color)
            .child(div().flex_1().min_w_0().truncate().child(title))
            .child(button)
            .context_menu(menu)
    }

    fn build_heading_menu(&self, browser: WeakEntity<Self>, menu: PopupMenu) -> PopupMenu {
        let item = |label: String, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let browser = browser.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                _ = browser.update(cx, |browser, cx| run(browser, window, cx));
            })
        };
        let menu = menu.item(item(tr!("Load again"), Self::reload).icon(IconName::RefreshCw));
        let server = self.connected_server(&self.current);
        if !server.is_some_and(|server| details::has_system_objects(server.engine())) {
            return menu;
        }
        let is_shown = self.shows_system(&self.current);
        menu.item(item(tr!("Show system objects"), Self::toggle_system_objects).checked(is_shown))
    }

    /// Whether the current database answers.
    fn render_foot(&self, cx: &App) -> impl IntoElement + use<> {
        let database = self.database(&self.current);
        let progress = database.map(|database| &database.progress);
        let is_connected = self.connected_server(&self.current).is_some();
        let answers_in = database.and_then(|database| database.answers_in);
        let (state, color): (String, Hsla) = match (progress, is_connected, answers_in) {
            (Some(Progress::Connecting { .. }), ..) => (tr!("Connecting"), theme::faint()),
            (Some(Progress::Failed(_)), ..) => (tr!("Not connected"), cx.theme().danger),
            (_, true, Some(answer)) => (
                tr!("Connected, %{milliseconds} ms", milliseconds = answer.as_millis().max(1)),
                cx.theme().link,
            ),
            (_, true, None) => (tr!("Connected"), cx.theme().link),
            (_, false, _) => (tr!("Not connected"), theme::faint()),
        };
        h_flex()
            .id("connection-state")
            .flex_shrink_0()
            .h_10()
            .px_2()
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(div().size(px(6.)).rounded_full().bg(color))
            .child(div().flex_1().min_w_0().truncate().child(state))
            .child(
                Button::new("settings")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Settings)
                    .tooltip(tr!("Settings"))
                    .on_click(|_, window, cx| open_settings(window, cx)),
            )
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        // The tree stays while nothing is found, because it has the focus that the next key goes to.
        let hint = self.rows.is_empty().then(|| {
            let hint = div().absolute().top_0().px_2().py_1().text_sm();
            hint.text_color(cx.theme().muted_foreground)
                .child(tr!("Nothing found in the databases that are open"))
        });
        let rows = self.rows.clone();
        let current = self.current.clone();
        let browser = cx.entity().downgrade();
        let toggling = browser.clone();
        let tree = tree(&self.tree, move |index, entry, _, _, cx| {
            let row_id = entry.item().id.clone();
            let Some(row) = rows.get(&row_id) else { return ListItem::new(index) };
            let browser = toggling.clone();
            let toggle = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                // Otherwise the click opens the table too.
                cx.stop_propagation();
                _ = browser.update(cx, |browser, cx| browser.toggle_columns(&row_id, window, cx));
            };
            render_row(index, entry, row, row.database == current, toggle, cx)
        })
        .context_menu(move |_, entry, menu, _, cx| {
            let row_id = entry.item().id.clone();
            let mut built = None;
            _ = browser.update(cx, |browser, cx| built = Some(browser.build_row_menu(row_id, menu, cx)));
            built.expect("the tree is drawn by its browser")
        });
        div()
            .relative()
            .size_full()
            .key_context(TREE_CONTEXT)
            .capture_any_mouse_down(cx.listener(Self::on_tree_mouse_down))
            .capture_action(cx.listener(|browser, _: &SelectUp, _, _| browser.moves_by_key = true))
            .capture_action(cx.listener(|browser, _: &SelectDown, _, _| browser.moves_by_key = true))
            .capture_action(cx.listener(Self::on_tree_left))
            .capture_action(cx.listener(|browser, _: &SelectRight, _, _| browser.toggles_by_key = true))
            .on_action(cx.listener(Self::on_open_tree_row))
            .on_key_down(cx.listener(Self::on_tree_key))
            .child(tree)
            .children(hint)
            .into_any_element()
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = (!self.hides_tree).then(|| self.render_sidebar(window, cx));
        let tabs = tab_row(&self.workbench, cx).into_any_element();
        frame(sidebar, Some(tabs), self.workbench.clone().into_any_element(), window, cx)
    }
}

/// The one in use keeps a row of its own.
fn mark_empty(databases: &mut [Database], empty: &[String], current: &str) {
    for database in databases {
        database.is_empty = database.name != current && empty.contains(&database.name);
    }
}

/// The branches that were open at the end of the last start. The other databases are closed, because showing what
/// is in them would mean connecting to each.
fn toggled_again(saved: &SavedTree, databases: &[Database], first_row: &SharedString) -> Toggled {
    let mut toggled: Toggled =
        saved.toggled.iter().map(|(row_id, is_open)| (row_id.clone().into(), *is_open)).collect();
    for database in databases {
        toggled.remove(&database_row(&database.name));
    }
    toggled.insert(first_row.clone(), true);
    toggled
}
