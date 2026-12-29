//! The right side of the window: queries, tables and other screens in tabs.

mod answer;
mod chart;
mod files;
mod keeper;
mod margin;
mod origin;
mod parameters;
mod pick;
mod plan;
mod query_tab;
mod recall;
mod review;
mod sides;
mod tabs;

use std::{
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Weak},
    time::Duration,
};

use gpui_kit::{
    assets::IconName,
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogFooter},
        notification::Notification,
        spinner::Spinner,
        v_flex,
    },
    *,
};

use super::{
    browser::ConnectionLost,
    diagram::DiagramScreen,
    grid::{OpenReference, WriteStatement},
    menus::key,
    parts::{message, retry_button},
    sidebar::{object_icon, relation_icon},
    structure::{HeaderSlot, StructureView, Subject},
    table_view::TableView,
};
use crate::{
    db::{
        Relation, Server,
        details::{Object, has_structure},
    },
    runtime,
    schema::{Schema, read_schema},
    workbench::{
        history::History,
        intent::is_query,
        saved::SavedQueries,
        session::{RememberedTable, SavedTab, SavedTabs, SavedTree, TableLook, TableName},
    },
};
use files::{FileEvent, QueryFiles};
pub use keeper::Keeper;
use origin::Origin;
use query_tab::QueryEvent;
pub use query_tab::{
    ExplainAndRun, ExplainQuery, FormatQuery, QueryTab, RunAll, RunQuery, SaveQuery, ShowHistory, ShowSaved,
    StopQuery, ToggleComment,
};
pub use recall::Recalled;
use sides::SideSwitch;
pub use tabs::tab_row;

/// A tab that nobody looked at for this long gives its rows back.
const REST_AFTER: Duration = Duration::from_secs(5 * 60);
/// Closed tabs that can be opened again.
const MAX_CLOSED: usize = 10;
const MAX_REMEMBERED_TABLES: usize = 200;

/// Goes to a tab by its place, counted from 0. The last key goes to the last tab, however many there are.
#[derive(Clone, PartialEq, Eq, Debug, Action)]
#[action(namespace = swale, no_json)]
pub struct GoToTab(pub usize);
const LAST_TAB: usize = 8;

actions!(swale, [AskAssistant, NewQuery, CloseTab, ReopenTab, NextTab, PreviousTab]);

pub fn init(cx: &mut App) {
    let mut keys = vec![
        key("secondary-t", NewQuery, None, cx),
        key("secondary-w", CloseTab, None, cx),
        key("secondary-shift-t", ReopenTab, None, cx),
        key("ctrl-tab", NextTab, None, cx),
        key("ctrl-shift-tab", PreviousTab, None, cx),
        key("secondary-i", AskAssistant, None, cx),
    ];
    keys.extend(
        (0..=LAST_TAB).map(|index| key(&format!("secondary-{}", index + 1), GoToTab(index), None, cx)),
    );
    cx.bind_keys(keys);
    query_tab::init(cx);
}

/// What a query needs to know about where it runs.
#[derive(Clone)]
pub struct Place {
    pub server: Arc<Server>,
    /// Where the history and the saved queries are.
    pub data_folder: PathBuf,
    /// Names the history file.
    pub connection_id: String,
    /// Empty when the engine has only one.
    pub database: String,
}

/// What a tab is about. It is enough to open the tab again, on another connection or at the next start.
#[derive(Clone)]
enum About {
    Query(QueryText),
    Table(Relation),
    /// From the last start. The table is looked up when its database opens.
    TableNamed {
        schema: String,
        name: String,
    },
    Object(Object),
    Tool(Tool),
}

#[derive(Clone, Default)]
struct QueryText {
    /// Names the tab while the query is not saved.
    number: usize,
    text: SharedString,
    saved_as: Option<String>,
    is_claudes: bool,
    /// For Claude, once the query is open.
    question: Option<String>,
}

type MakeTool = Rc<dyn Fn(Arc<Server>, &mut Window, &mut App) -> AnyView>;

/// A screen that some other part of the app draws.
#[derive(Clone)]
pub struct Tool {
    /// Tells whether it is already open for a database.
    pub key: &'static str,
    /// In English.
    pub title: &'static str,
    pub icon: IconName,
    pub make: MakeTool,
}

/// What a tab shows while it is open. Each side of a table is made when it is first looked at.
enum View {
    Query { view: Entity<QueryTab>, _events: Subscription },
    Table { data: Option<OpenView<TableView>>, structure: Option<OpenView<StructureView>> },
    Tool(AnyView),
}

struct OpenView<V> {
    view: Entity<V>,
    _events: Vec<Subscription>,
}

struct Opened {
    server: Arc<Server>,
    view: View,
}

struct Tab {
    id: usize,
    /// Empty when the engine has only one.
    database: String,
    about: About,
    /// None until the tab is first looked at, and again when its connection broke or its rows were put away.
    opened: Option<Opened>,
    /// Why it cannot be opened.
    problem: Option<SharedString>,
    /// Runs while another tab is in front.
    resting: Option<Task<()>>,
    /// How a table was left. Its view knows better while it is open.
    look: TableLook,
}

/// The button that does what a dialog is for, the same as Enter in its field.
pub fn dialog_button(id: &'static str, label: String) -> DialogFooter {
    let button = Button::new(id).primary().label(label);
    // The action fills what is around it, and that is only as wide as the button.
    DialogFooter::new().child(div().flex_none().child(DialogAction::new().child(button)))
}

/// The side of an open table that is on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Data,
    Structure,
}

/// Another tab came to the front.
pub struct TabShown {
    pub database: String,
    /// None for a query or a tool.
    pub subject: Option<Subject>,
}

/// The tab in front needs a connection to this database. `connected` or `connection_failed` is the answer.
pub struct ServerNeeded(pub String);

/// A statement ran in this database that may have made or dropped a table.
pub struct DataChanged(pub String);

/// What `saved_tabs` returns is different now.
pub struct TabsChanged;

pub struct Workbench {
    data_folder: PathBuf,
    connection_id: String,
    tabs: Vec<Tab>,
    current: usize,
    /// Every table that was opened, the last one first.
    tables: Vec<RememberedTable>,
    tree: SavedTree,
    next_id: usize,
    closed: Vec<(String, About)>,
    /// Open connections by database. Only tabs and the tree keep them open.
    servers: HashMap<String, Weak<Server>>,
    /// By database. Read once, and shared by its queries.
    schemas: HashMap<String, Arc<Schema>>,
    /// The database of a new query when no tab is open.
    home: String,
    first_page: Option<Tool>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Shared by all queries.
    files: Entity<QueryFiles>,
    _file_events: Option<Subscription>,
}

impl EventEmitter<ServerNeeded> for Workbench {}
impl EventEmitter<TabShown> for Workbench {}
impl EventEmitter<TabsChanged> for Workbench {}
impl EventEmitter<DataChanged> for Workbench {}

impl Focusable for Workbench {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Workbench {
    pub fn new(data_folder: PathBuf, connection_id: String, home: String, cx: &mut Context<Self>) -> Self {
        let files = cx.new(|_| QueryFiles::new(&data_folder));
        Self {
            data_folder,
            connection_id,
            tabs: Vec::new(),
            current: 0,
            tables: Vec::new(),
            tree: SavedTree::default(),
            next_id: 1,
            closed: Vec::new(),
            servers: HashMap::new(),
            schemas: HashMap::new(),
            home,
            first_page: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            files,
            _file_events: None,
        }
    }

    // Connections

    /// A database is open. Its tabs that waited for that can open now.
    pub fn connected(
        &mut self,
        database: &str,
        server: &Arc<Server>,
        relations: &[Relation],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.servers.insert(database.to_owned(), Arc::downgrade(server));
        let is_named = |tab: &Tab| matches!(tab.about, About::TableNamed { .. });
        let front_was_named = self.tabs.get(self.current).is_some_and(is_named);
        for tab in self.tabs.iter_mut().filter(|tab| tab.database == database) {
            tab.problem = None;
            if let About::TableNamed { schema, name } = &tab.about {
                let is_it = |relation: &&Relation| relation.schema == *schema && relation.name == *name;
                if let Some(relation) = relations.iter().find(is_it) {
                    tab.about = About::Table(relation.clone());
                }
            }
        }
        // They were dropped since the last start.
        self.leave_out(|tab| tab.database == database && matches!(tab.about, About::TableNamed { .. }), cx);
        if self.tabs.is_empty() {
            self.show_first_page_if_empty(window, cx);
        } else {
            if front_was_named {
                self.announce_front(cx);
            }
            self.open_current(window, cx);
        }
    }

    /// The server does not have this database any more. Its queries stay, because their texts exist nowhere else.
    pub fn database_is_gone(&mut self, database: &str, window: &mut Window, cx: &mut Context<Self>) {
        let home = self.home.clone();
        for tab in self.tabs.iter_mut().filter(|tab| tab.database == database) {
            if matches!(tab.about, About::Query(_)) && home != database {
                tab.put_away(cx);
                tab.database.clone_from(&home);
            }
        }
        self.leave_out(|tab| tab.database == database && matches!(tab.about, About::TableNamed { .. }), cx);
        self.connection_failed(database, &tr!("This database is not on the server any more"), cx);
        self.start(window, cx);
    }

    /// Closes tabs without a word.
    fn leave_out(&mut self, is_gone: impl Fn(&Tab) -> bool, cx: &mut Context<Self>) {
        let in_front = self.tabs.get(self.current).map(|tab| tab.id);
        self.tabs.retain(|tab| !is_gone(tab));
        let index = self.tabs.iter().position(|tab| Some(tab.id) == in_front);
        self.current = index.unwrap_or_else(|| self.current.min(self.tabs.len().saturating_sub(1)));
        cx.emit(TabsChanged);
        cx.notify();
    }

    /// Asks for what the tab in front needs, once there is someone to answer.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            self.show_first_page_if_empty(window, cx);
        } else {
            self.show(self.current, window, cx);
        }
    }

    pub fn connection_failed(&mut self, database: &str, error: &str, cx: &mut Context<Self>) {
        let waiting = |tab: &&mut Tab| tab.database == database && tab.opened.is_none();
        self.tabs.iter_mut().filter(waiting).for_each(|tab| tab.problem = Some(error.to_owned().into()));
        cx.notify();
    }

    /// Whether closing this connection would take something from an open tab.
    pub fn uses(&self, server: &Arc<Server>) -> bool {
        self.tabs.iter().filter_map(|tab| tab.opened.as_ref()).any(|open| Arc::ptr_eq(&open.server, server))
    }

    /// Where a new query goes when no tab is open.
    pub fn set_home(&mut self, database: String, cx: &mut Context<Self>) {
        // Tabs from before the first connection do not know it yet.
        if self.home.is_empty() {
            for tab in self.tabs.iter_mut().filter(|tab| tab.database.is_empty()) {
                tab.database.clone_from(&database);
            }
        }
        self.home = database;
        cx.emit(TabsChanged);
    }

    fn server_of(&self, database: &str) -> Option<Arc<Server>> {
        self.servers.get(database)?.upgrade().filter(|server| !server.is_closed())
    }

    /// The tabs of this database open again on a new connection.
    pub fn lose_connection(&mut self, database: &str, cx: &mut Context<Self>) {
        for tab in self.tabs.iter_mut().filter(|tab| tab.database == database) {
            if tab.opened.as_ref().is_some_and(|open| open.server.is_closed()) && !tab.has_changes(cx) {
                tab.put_away(cx);
            }
        }
        cx.emit(ServerNeeded(database.to_owned()));
        cx.notify();
    }

    // Opening

    /// Goes to its tab when the table is already open.
    pub fn open_table(
        &mut self,
        database: &str,
        relation: Relation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_it = |about: &About| matches!(about, About::Table(open) if open.id == relation.id);
        self.open(database, is_it, About::Table(relation.clone()), window, cx);
    }

    /// A table with only these rows, in the tab where it is already open if there is one.
    pub fn open_filtered(
        &mut self,
        table: TableName,
        filter: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_it = |tab: &Tab| tab.about.table_name(&tab.database).as_ref() == Some(&table);
        let index = self.tabs.iter().position(is_it);
        let index = index.unwrap_or_else(|| {
            // Its database is open, so `connected` finds the table at once.
            let TableName { database, schema, name } = table;
            self.add(&database, About::TableNamed { schema, name });
            self.tabs.len() - 1
        });
        let tab = &mut self.tabs[index];
        tab.look.shows_structure = false;
        let shown = tab.table().cloned();
        if shown.is_none() {
            tab.look.filter.clone_from(&filter);
        }
        self.show(index, window, cx);
        self.scroll.scroll_to_item(self.current);
        if let Some(view) = shown {
            // Asks first when there are changes that are not saved.
            view.update(cx, |view, cx| view.apply_filter(filter, window, cx));
        }
    }

    pub fn open_object(
        &mut self,
        database: &str,
        object: Object,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_it = |about: &About| matches!(about, About::Object(open) if *open == object);
        self.open(database, is_it, About::Object(object.clone()), window, cx);
    }

    pub fn open_tool(&mut self, database: &str, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let is_it = |about: &About| matches!(about, About::Tool(open) if open.key == tool.key);
        self.open(database, is_it, About::Tool(tool.clone()), window, cx);
    }

    fn open(
        &mut self,
        database: &str,
        is_it: impl Fn(&About) -> bool,
        about: About,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.tabs.iter().position(|tab| tab.database == database && is_it(&tab.about));
        match index {
            Some(index) => {
                self.show(index, window, cx);
                self.scroll.scroll_to_item(index);
            }
            None => self.push(database, about, window, cx),
        }
    }

    pub fn new_query(&mut self, database: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.push(database, About::Query(QueryText::default()), window, cx);
    }

    /// Asks Claude in a query of its own.
    pub fn ask_about(
        &mut self,
        database: &str,
        question: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = QueryText { question: Some(question), ..QueryText::default() };
        self.push(database, About::Query(query), window, cx);
    }

    /// From the field that takes both. A query opens, and a question goes to Claude, whose answer opens as a
    /// query too. Neither runs by itself.
    pub fn start_from(&mut self, database: &str, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server_of(database) else {
            return window.push_notification(Notification::error(tr!("The connection was lost")), cx);
        };
        if is_query(&text, server.engine()) {
            self.open_text(database, text, window, cx);
        } else {
            self.ask_about(database, text, window, cx);
        }
    }

    /// As a query that waits for the person to run it.
    pub fn open_text(&mut self, database: &str, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let query = QueryText { text: text.into(), ..QueryText::default() };
        self.push(database, About::Query(query), window, cx);
    }

    /// The queries that ran on this connection.
    pub fn history(&self) -> History {
        History::of_connection(&self.data_folder, &self.connection_id)
    }

    /// Stands there whenever nothing else is open.
    pub fn set_first_page(&mut self, page: Tool, window: &mut Window, cx: &mut Context<Self>) {
        self.first_page = Some(page);
        self.show_first_page_if_empty(window, cx);
    }

    fn show_first_page_if_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty()
            && let Some(page) = self.first_page.clone()
        {
            self.push(&self.home.clone(), About::Tool(page), window, cx);
        }
    }

    /// In the query in front, or in a new one beside a table.
    fn focus_assistant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_query().is_none() {
            self.new_query(&self.current_database().to_owned(), window, cx);
        }
        if let Some(query) = self.current_query() {
            query.update(cx, |query, cx| query.focus_assistant(window, cx));
        }
    }

    fn add(&mut self, database: &str, mut about: About) {
        let id = self.next_id;
        self.next_id += 1;
        if let About::Query(query) = &mut about {
            query.number = id;
        }
        let database = database.to_owned();
        let look = self.remembered_look(&database, &about);
        self.tabs.push(Tab { id, database, about, opened: None, problem: None, resting: None, look });
    }

    /// As the table was left, but with all of its rows.
    fn remembered_look(&self, database: &str, about: &About) -> TableLook {
        let table = about.table_name(database);
        let remembered = self.tables.iter().find(|remembered| Some(&remembered.table) == table.as_ref());
        let look = remembered.map(|remembered| remembered.look.clone()).unwrap_or_default();
        TableLook { filter: String::new(), conditions: Vec::new(), ..look }
    }

    /// The tables opened last, the newest first.
    pub fn last_opened(&self) -> impl Iterator<Item = &TableName> {
        self.tables.iter().map(|remembered| &remembered.table)
    }

    pub fn tree(&self) -> &SavedTree {
        &self.tree
    }

    /// Notes what the tree looks like, for the next start.
    pub fn set_tree(&mut self, tree: SavedTree, cx: &mut Context<Self>) {
        if self.tree != tree {
            self.tree = tree;
            cx.emit(TabsChanged);
        }
    }

    fn push(&mut self, database: &str, about: About, window: &mut Window, cx: &mut Context<Self>) {
        self.add(database, about);
        self.show(self.tabs.len() - 1, window, cx);
        self.scroll.scroll_to_item(self.current);
    }

    /// Makes what the tab in front shows, unless it is there already.
    fn open_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.current).filter(|tab| tab.problem.is_none()) else { return };
        let is_ready = match (&tab.about, tab.opened.as_ref().map(|open| &open.view)) {
            (_, None) => false,
            (_, Some(View::Table { data, structure })) => {
                if self.shows_data(tab) {
                    data.is_some()
                } else {
                    structure.is_some()
                }
            }
            _ => true,
        };
        if is_ready {
            return;
        }
        let database = tab.database.clone();
        let server =
            tab.opened.as_ref().map(|open| open.server.clone()).or_else(|| self.server_of(&database));
        let Some(server) = server else {
            cx.emit(ServerNeeded(database));
            return cx.notify();
        };
        match tab.about.clone() {
            // The names of the tables come with the connection.
            About::TableNamed { .. } => cx.emit(ServerNeeded(database)),
            About::Query(query) => {
                let view = self.make_query(server.clone(), &database, query, window, cx);
                self.set_opened(server, view);
            }
            About::Tool(tool) => {
                let view = View::Tool((tool.make)(server.clone(), window, cx));
                self.set_opened(server, view);
            }
            About::Table(relation) if self.shows_data(tab) => {
                let look = tab.look.clone();
                let view = cx.new(|cx| TableView::new(server.clone(), relation, look, window, cx));
                if self.has_structure(tab) {
                    let switch = self.side_switch(Side::Data, cx);
                    view.update(cx, |view, cx| view.set_header_slot(switch.into(), cx));
                }
                let mut events = self.watch(&view, database.clone(), cx);
                events.push(cx.subscribe_in(
                    &view,
                    window,
                    move |workbench, _, reference: &OpenReference, window, cx| {
                        let OpenReference { schema, table, filter } = reference.clone();
                        let table = TableName { database: database.clone(), schema, name: table };
                        workbench.open_filtered(table, filter, window, cx);
                    },
                ));
                let written_in = tab.database.clone();
                events.push(cx.subscribe_in(
                    &view,
                    window,
                    move |workbench, _, statement: &WriteStatement, window, cx| {
                        workbench.open_text(&written_in, statement.0.clone(), window, cx);
                    },
                ));
                let (data, _) = self.sides(server);
                *data = Some(OpenView { view, _events: events });
            }
            About::Table(relation) => {
                self.open_structure(server, database, Subject::Relation(relation), cx);
            }
            About::Object(object) => self.open_structure(server, database, Subject::Object(object), cx),
        }
        cx.notify();
    }

    fn open_structure(
        &mut self,
        server: Arc<Server>,
        database: String,
        subject: Subject,
        cx: &mut Context<Self>,
    ) {
        let switch = matches!(subject, Subject::Relation(_)).then(|| self.side_switch(Side::Structure, cx));
        let slot = switch.map(|switch| -> HeaderSlot { Rc::new(move |_| switch.clone().into_any_element()) });
        let view = cx.new(|cx| StructureView::new(server.clone(), subject, slot, cx));
        let events = self.watch(&view, database, cx);
        let (_, structure) = self.sides(server);
        *structure = Some(OpenView { view, _events: events });
    }

    fn watch<V: EventEmitter<ConnectionLost>>(
        &self,
        view: &Entity<V>,
        database: String,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        vec![
            cx.subscribe(view, move |workbench, _, ConnectionLost, cx| {
                workbench.lose_connection(&database, cx);
            }),
            // Its filter, order and widths are part of what is saved.
            cx.observe(view, |_, _, cx| cx.emit(TabsChanged)),
        ]
    }

    fn set_opened(&mut self, server: Arc<Server>, view: View) {
        self.tabs[self.current].opened = Some(Opened { server, view });
    }

    /// The two sides of the table in front.
    fn sides(
        &mut self,
        server: Arc<Server>,
    ) -> (&mut Option<OpenView<TableView>>, &mut Option<OpenView<StructureView>>) {
        let empty = || Opened { server, view: View::Table { data: None, structure: None } };
        match &mut self.tabs[self.current].opened.get_or_insert_with(empty).view {
            View::Table { data, structure } => (data, structure),
            _ => unreachable!("a tab never changes from a query to a table"),
        }
    }

    fn make_query(
        &mut self,
        server: Arc<Server>,
        database: &str,
        query: QueryText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> View {
        let schema = self.schema_of(database, cx);
        let place = Place {
            server,
            data_folder: self.data_folder.clone(),
            connection_id: self.connection_id.clone(),
            database: database.to_owned(),
        };
        // Here, because only now there is a window.
        let on_file_event = Self::on_file_event;
        let shared = self.files.clone();
        self._file_events.get_or_insert_with(|| cx.subscribe_in(&shared, window, on_file_event));
        let files = shared.clone();
        let view = cx.new(|cx| {
            let origin = Origin::of_other_text(&query.text, query.is_claudes, cx);
            let mut tab = QueryTab::new(place, query.text, origin, query.number, schema, files, window, cx);
            if let Some(name) = query.saved_as {
                tab.restore_saved_name(name, cx);
            }
            if let Some(question) = query.question {
                tab.ask_about(question, window, cx);
            }
            tab
        });
        // It is asked once.
        if let About::Query(query) = &mut self.tabs[self.current].about {
            query.question = None;
        }
        let events = cx.subscribe_in(&view, window, Self::on_query_event);
        view.update(cx, |query, cx| query.focus(window, cx));
        View::Query { view, _events: events }
    }

    fn on_query_event(
        &mut self,
        view: &Entity<QueryTab>,
        event: &QueryEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let database = view.read(cx).place().database.clone();
        match event {
            QueryEvent::ConnectionLost => self.lose_connection(&database, cx),
            QueryEvent::DataChanged => cx.emit(DataChanged(database)),
            QueryEvent::Changed => {
                cx.emit(TabsChanged);
                cx.notify();
            }
            QueryEvent::FileChanged => view.update(cx, |query, cx| query.take_text_of_file(window, cx)),
            QueryEvent::OpenText { text, saved_as } => {
                let query =
                    QueryText { text: text.clone(), saved_as: saved_as.clone(), ..QueryText::default() };
                self.push(&database, About::Query(query), window, cx);
            }
        }
    }

    fn on_file_event(
        &mut self,
        _: &Entity<QueryFiles>,
        event: &FileEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FileEvent::New => self.new_query(&self.current_database().to_owned(), window, cx),
            FileEvent::Open(name) => self.open_file(name, window, cx),
            FileEvent::Renamed { from, to } => {
                for tab in &mut self.tabs {
                    if let Some(query) = tab.query() {
                        query.update(cx, |query, cx| query.rename_saved(from, to, cx));
                    }
                    if let About::Query(QueryText { saved_as: Some(name), .. }) = &mut tab.about
                        && name == from
                    {
                        name.clone_from(to);
                    }
                }
                cx.notify();
            }
        }
    }

    /// The tab that has the file, or else a new one.
    fn open_file(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let database = self.current_database().to_owned();
        let shows_it = |tab: &Tab| match (&tab.about, tab.query()) {
            _ if tab.database != database => false,
            (_, Some(query)) => query.read(cx).saved_as() == Some(name),
            (About::Query(query), None) => query.saved_as.as_deref() == Some(name),
            _ => false,
        };
        if let Some(index) = self.tabs.iter().position(shows_it) {
            self.show(index, window, cx);
            return self.scroll.scroll_to_item(index);
        }
        match SavedQueries::in_data_folder(&self.data_folder).read(name) {
            Ok(text) => {
                let query =
                    QueryText { text: text.into(), saved_as: Some(name.to_owned()), ..QueryText::default() };
                self.push(&database, About::Query(query), window, cx);
            }
            Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
        }
    }

    // Sides of a table

    fn shows_data(&self, tab: &Tab) -> bool {
        match tab.about {
            About::Table(_) => !tab.look.shows_structure || !self.has_structure(tab),
            _ => false,
        }
    }

    fn has_structure(&self, tab: &Tab) -> bool {
        let server = tab.opened.as_ref().map(|open| open.server.clone());
        server.or_else(|| self.server_of(&tab.database)).is_some_and(|server| has_structure(server.engine()))
    }

    fn side_switch(&self, shown: Side, cx: &mut Context<Self>) -> Entity<SideSwitch> {
        let workbench = cx.weak_entity();
        cx.new(|_| SideSwitch { workbench, shown })
    }

    pub fn show_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.current) {
            tab.look.shows_structure = side == Side::Structure;
        }
        self.open_current(window, cx);
        cx.emit(TabsChanged);
        cx.notify();
    }

    // Names for suggestions

    fn schema_of(&mut self, database: &str, cx: &mut Context<Self>) -> Arc<Schema> {
        if let Some(schema) = self.schemas.get(database) {
            return schema.clone();
        }
        self.schemas.insert(database.to_owned(), Arc::default());
        self.read_schema(database, cx);
        Arc::default()
    }

    /// After its tables were listed again, so the queries that are open know the new names.
    pub fn read_schema_again(&mut self, database: &str, cx: &mut Context<Self>) {
        if self.schemas.contains_key(database) {
            self.read_schema(database, cx);
        }
    }

    /// Without the names the editor still suggests the keywords.
    fn read_schema(&self, database: &str, cx: &mut Context<Self>) {
        let Some(server) = self.server_of(database) else { return };
        let database = database.to_owned();
        let schema = runtime::spawn(cx, async move { read_schema(&server).await });
        cx.spawn(async move |workbench, cx| {
            let Ok(schema) = schema.await else { return };
            _ = workbench.update(cx, |workbench, cx| {
                workbench.finish_schema(database, Arc::new(schema), cx);
            });
        })
        .detach();
    }

    fn finish_schema(&mut self, database: String, schema: Arc<Schema>, cx: &mut Context<Self>) {
        for tab in self.tabs.iter().filter(|tab| tab.database == database) {
            if let Some(view) = tab.query() {
                view.update(cx, |query, cx| query.suggest_from(schema.clone(), cx));
            }
        }
        self.schemas.insert(database, schema);
    }

    // Moving between tabs

    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let index = index.min(self.tabs.len().saturating_sub(1));
        if index != self.current {
            self.start_resting(self.current, cx);
        }
        self.current = index;
        self.note_table(index, cx);
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.resting = None;
        }
        self.announce_front(cx);
        self.open_current(window, cx);
        self.focus_current(window, cx);
        cx.emit(TabsChanged);
        cx.notify();
    }

    fn announce_front(&self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.current) else { return };
        let subject = match &tab.about {
            About::Table(relation) => Some(Subject::Relation(relation.clone())),
            About::Object(object) => Some(Subject::Object(object.clone())),
            _ => None,
        };
        cx.emit(TabShown { database: tab.database.clone(), subject });
    }

    /// Reads again what the tab in front shows. False when it shows nothing of the server by itself.
    pub fn reload_current(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.tabs.get(self.current) else { return false };
        let shows_data = self.shows_data(tab);
        match tab.opened.as_ref().map(|open| &open.view) {
            Some(View::Table { data: Some(open), .. }) if shows_data => {
                open.view.update(cx, |view, cx| view.reload(window, cx));
                true
            }
            Some(View::Table { structure: Some(open), .. }) if !shows_data => {
                open.view.update(cx, |view, cx| view.read_again(cx));
                true
            }
            Some(View::Tool(view)) => {
                let Ok(diagram) = view.clone().downcast::<DiagramScreen>() else { return false };
                diagram.update(cx, |diagram, cx| diagram.reload(cx));
                true
            }
            _ => false,
        }
    }

    pub fn focus_current(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(query) = self.current_query() {
            query.update(cx, |query, cx| query.focus(window, cx));
        } else if let Some((table, _)) = self.shown_table() {
            table.update(cx, |table, cx| table.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }
    }

    /// The key of the page in front, unless a query or a table is there.
    pub fn current_tool(&self) -> Option<&'static str> {
        match &self.tabs.get(self.current)?.about {
            About::Tool(tool) => Some(tool.key),
            _ => None,
        }
    }

    /// Only for a page that has nothing to lose.
    pub fn make_tool_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_tool().is_some() {
            self.tabs[self.current].opened = None;
            self.open_current(window, cx);
        }
    }

    fn start_resting(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(index) else { return };
        let id = tab.id;
        tab.resting = Some(cx.spawn(async move |workbench, cx| {
            cx.background_executor().timer(REST_AFTER).await;
            _ = workbench.update(cx, |workbench, cx| workbench.rest(id, cx));
        }));
    }

    /// Keeps what the person wrote, and drops what the server can send again.
    // shortcut: a table loses its filter and order here, worth keeping once the table view can take them back
    fn rest(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else { return };
        match &tab.about {
            // A tool may be in the middle of something.
            About::Tool(_) => {}
            About::Query(_) => {
                if let Some(view) = tab.query() {
                    view.update(cx, |query, cx| query.put_rows_away(cx));
                }
            }
            _ if tab.has_changes(cx) => {}
            _ => tab.opened = None,
        }
    }

    /// Rows changed, so every other tab reads them again when it is looked at. Unsaved changes stay.
    pub fn rest_others(&mut self, cx: &mut Context<Self>) {
        let others = self.tabs.iter().enumerate().filter(|(index, _)| *index != self.current);
        let others: Vec<usize> = others.map(|(_, tab)| tab.id).collect();
        for id in others {
            self.rest(id, cx);
        }
    }

    /// It is the table that was opened last now, and this is how it looks.
    fn note_table(&mut self, index: usize, cx: &App) {
        let Some(tab) = self.tabs.get(index) else { return };
        let Some(table) = tab.about.table_name(&tab.database) else { return };
        let look = tab.current_look(cx);
        self.tables.retain(|remembered| remembered.table != table);
        self.tables.insert(0, RememberedTable { table, look });
        self.tables.truncate(MAX_REMEMBERED_TABLES);
    }

    /// Keeps the order in which tables were opened.
    fn note_look(&mut self, index: usize, cx: &App) {
        let Some(tab) = self.tabs.get(index) else { return };
        let table = tab.about.table_name(&tab.database);
        let look = tab.current_look(cx);
        if let Some(noted) = self.tables.iter_mut().find(|noted| Some(&noted.table) == table.as_ref()) {
            noted.look = look;
        }
    }

    fn close(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else { return };
        let Some(view) = tab.table().filter(|_| tab.has_changes(cx)).cloned() else {
            return self.close_now(index, window, cx);
        };
        let id = tab.id;
        Self::leave_table(&view, window, cx, move |workbench, window, cx| {
            if let Some(index) = workbench.tabs.iter().position(|tab| tab.id == id) {
                workbench.close_now(index, window, cx);
            }
        });
    }

    fn close_now(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.note_look(index, cx);
        let mut tab = self.tabs.remove(index);
        tab.put_away(cx);
        let is_worth_keeping = match &tab.about {
            About::Query(query) => !query.text.trim().is_empty(),
            // It comes back by itself.
            About::Tool(tool) => self.first_page.as_ref().is_none_or(|page| page.key != tool.key),
            _ => true,
        };
        if is_worth_keeping {
            self.closed.push((tab.database, tab.about));
            let surplus = self.closed.len().saturating_sub(MAX_CLOSED);
            self.closed.drain(..surplus);
        }
        if index < self.current || self.current == self.tabs.len() {
            self.current = self.current.saturating_sub(1);
        }
        self.show(self.current, window, cx);
        self.show_first_page_if_empty(window, cx);
    }

    /// Whether closing the window would lose edited rows.
    pub fn has_changes(&self, cx: &App) -> bool {
        self.tabs.iter().any(|tab| tab.has_changes(cx))
    }

    /// Goes on at once without unsaved changes, and otherwise only when the person agrees to lose them.
    pub fn leave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        go_on: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        self.leave_each(Rc::new(go_on), window, cx);
    }

    fn leave_each(
        &mut self,
        go_on: Rc<dyn Fn(&mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tabs.iter().position(|tab| tab.has_changes(cx)) else {
            // The caller may be busy with this workbench.
            return window.defer(cx, move |window, cx| go_on(window, cx));
        };
        self.show(index, window, cx);
        let Some(view) = self.tabs[index].table().cloned() else { return };
        Self::leave_table(&view, window, cx, move |workbench, window, cx| {
            // There may be another one.
            workbench.leave_each(go_on.clone(), window, cx);
        });
    }

    fn leave_table(
        view: &Entity<TableView>,
        window: &mut Window,
        cx: &mut Context<Self>,
        go_on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let workbench = cx.entity().downgrade();
        let go_on = Rc::new(go_on);
        view.update(cx, |view, cx| {
            view.leave(window, cx, move |window, cx| {
                let (workbench, go_on) = (workbench.clone(), go_on.clone());
                // The table view and maybe the workbench are busy until this returns.
                window.defer(cx, move |window, cx| {
                    _ = workbench.update(cx, |workbench, cx| go_on(workbench, window, cx));
                });
            });
        });
    }

    /// Closes every tab that `is_kept` says no to, except those that would lose changes.
    fn close_others(&mut self, is_kept: impl Fn(usize) -> bool, window: &mut Window, cx: &mut Context<Self>) {
        for index in (0..self.tabs.len()).rev().filter(|index| !is_kept(*index)) {
            if !self.tabs[index].has_changes(cx) {
                self.close_now(index, window, cx);
            }
        }
    }

    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let Some(current_id) = self.tabs.get(self.current).map(|tab| tab.id) else { return };
        if from >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to.min(self.tabs.len()), tab);
        self.current = self.tabs.iter().position(|tab| tab.id == current_id).unwrap_or(0);
        cx.emit(TabsChanged);
        cx.notify();
    }

    fn step(&mut self, steps: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.show((self.current + steps) % self.tabs.len(), window, cx);
            self.scroll.scroll_to_item(self.current);
        }
    }

    /// The database of the tab in front.
    pub fn current_database(&self) -> &str {
        self.tabs.get(self.current).map_or(&self.home, |tab| &tab.database)
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((database, about)) = self.closed.pop() {
            self.push(&database, about, window, cx);
        }
    }

    // The last start

    /// Texts and names, without rows.
    pub fn saved_tabs(&self, cx: &App) -> SavedTabs {
        let saved = |tab: &Tab| {
            let database = tab.database.clone();
            match &tab.about {
                About::Query(query) => {
                    let QueryText { text, saved_as, is_claudes, .. } = tab.current_text(query, cx);
                    Some(SavedTab::Query { database, text: text.to_string(), saved_as, is_claudes })
                }
                About::Table(_) | About::TableNamed { .. } => {
                    let table = tab.about.table_name(&database)?;
                    Some(SavedTab::Table { table, look: tab.current_look(cx) })
                }
                About::Object(_) | About::Tool(_) => None,
            }
        };
        let kept: Vec<(usize, SavedTab)> =
            self.tabs.iter().enumerate().filter_map(|(index, tab)| Some((index, saved(tab)?))).collect();
        let current = kept.iter().position(|(index, _)| *index == self.current).unwrap_or(0);
        SavedTabs {
            database: self.home.clone(),
            current,
            tabs: kept.into_iter().map(|(_, tab)| tab).collect(),
            tables: self.tables.clone(),
            tree: self.tree.clone(),
        }
    }

    /// Only the tab in front opens. The others do when they are looked at.
    pub fn restore(&mut self, saved: SavedTabs, window: &mut Window, cx: &mut Context<Self>) {
        let last_opened = saved.tables;
        self.tree = saved.tree;
        for tab in saved.tabs {
            match tab {
                SavedTab::Query { database, text, saved_as, is_claudes } => {
                    let query = QueryText { text: text.into(), saved_as, is_claudes, ..QueryText::default() };
                    self.add(&database, About::Query(query));
                }
                SavedTab::Table { table: TableName { database, schema, name }, look } => {
                    self.add(&database, About::TableNamed { schema, name });
                    if let Some(tab) = self.tabs.last_mut() {
                        tab.look = look;
                    }
                }
            }
        }
        if !self.tabs.is_empty() {
            self.show(saved.current, window, cx);
        }
        // Showing the tab in front is not opening its table.
        self.tables = last_opened;
    }

    /// The table whose rows are in front, with its name.
    pub fn shown_table(&self) -> Option<(Entity<TableView>, &str)> {
        let tab = self.tabs.get(self.current).filter(|tab| self.shows_data(tab))?;
        let About::Table(relation) = &tab.about else { return None };
        Some((tab.table()?.clone(), &relation.name))
    }

    // For tests

    pub fn current_table(&self) -> Option<Entity<TableView>> {
        self.tabs.get(self.current)?.table().cloned()
    }

    pub fn current_query(&self) -> Option<Entity<QueryTab>> {
        self.tabs.get(self.current)?.query().cloned()
    }

    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    // Rendering

    fn title(&self, tab: &Tab, cx: &App) -> (SharedString, IconName) {
        match &tab.about {
            About::Query(query) => {
                let title = match tab.query() {
                    Some(view) => view.read(cx).title(cx),
                    None => query_tab::title(query.number, query.saved_as.as_deref()),
                };
                (title, IconName::Terminal)
            }
            About::Table(relation) => {
                (self.table_title(tab, &relation.schema, &relation.name), relation_icon(relation.kind))
            }
            About::TableNamed { schema, name } => (self.table_title(tab, schema, name), IconName::Table2),
            About::Object(object) => (object.name.clone().into(), object_icon(object.kind)),
            About::Tool(tool) => (tr!(tool.title).into(), tool.icon),
        }
    }

    /// The name with the database and the schema around it, for the tooltip.
    fn whole_name(&self, tab: &Tab, cx: &App) -> SharedString {
        let (schema, name) = match &tab.about {
            About::Table(relation) => (relation.schema.as_str(), relation.name.clone()),
            About::TableNamed { schema, name } => (schema.as_str(), name.clone()),
            About::Query(_) | About::Object(_) | About::Tool(_) => ("", self.title(tab, cx).0.to_string()),
        };
        let places = [tab.database.as_str(), schema, &name];
        let places: Vec<_> = places.into_iter().filter(|place| !place.is_empty()).collect();
        places.join(" / ").into()
    }

    /// Says where the table is when another tab has one of the same name.
    fn table_title(&self, tab: &Tab, schema: &str, name: &str) -> SharedString {
        let namesake = self.tabs.iter().find(|other| {
            let other_name = match &other.about {
                About::Table(relation) => Some(&relation.name),
                About::TableNamed { name, .. } => Some(name),
                _ => None,
            };
            other.id != tab.id && other_name.is_some_and(|other_name| other_name == name)
        });
        let place = match namesake {
            None => "",
            Some(other) if other.database == tab.database => schema,
            Some(_) => &tab.database,
        };
        if place.is_empty() { name.to_owned().into() } else { format!("{place}.{name}").into() }
    }

    fn render_current(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.tabs.get(self.current) else {
            return message(
                tr!("Nothing open"),
                tr!("Choose a table on the left, or press ⌘T for a query."),
                cx,
            )
            .into_any_element();
        };
        let shows_data = self.shows_data(tab);
        let view: Option<AnyView> = tab.opened.as_ref().and_then(|open| match &open.view {
            View::Query { view, .. } => Some(view.clone().into()),
            View::Table { data, .. } if shows_data => data.as_ref().map(|open| open.view.clone().into()),
            View::Table { structure, .. } => structure.as_ref().map(|open| open.view.clone().into()),
            View::Tool(view) => Some(view.clone()),
        });
        match (view, &tab.problem) {
            (Some(view), _) => view.into_any_element(),
            (None, Some(problem)) => {
                let retry = cx.listener(|workbench, _: &ClickEvent, window, cx| workbench.retry(window, cx));
                message(tr!("This could not be opened"), problem.clone(), cx)
                    .child(retry_button(retry))
                    .into_any_element()
            }
            (None, None) => message(tr!("Connecting"), "", cx).child(Spinner::new()).into_any_element(),
        }
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.current) {
            tab.problem = None;
            self.open_current(window, cx);
        }
    }
}

impl About {
    /// None for everything but a table.
    fn table_name(&self, database: &str) -> Option<TableName> {
        let (About::Table(Relation { schema, name, .. }) | About::TableNamed { schema, name }) = self else {
            return None;
        };
        Some(TableName { database: database.to_owned(), schema: schema.clone(), name: name.clone() })
    }
}

impl Tab {
    /// What the editor holds, or what it held when it was last there.
    fn current_text(&self, before: &QueryText, cx: &App) -> QueryText {
        let Some(view) = self.query().map(|view| view.read(cx)) else { return before.clone() };
        QueryText {
            text: view.text(cx),
            saved_as: view.saved_as().map(str::to_owned),
            is_claudes: view.is_claudes(cx),
            ..before.clone()
        }
    }

    fn current_look(&self, cx: &App) -> TableLook {
        match self.table() {
            Some(view) => TableLook { shows_structure: self.look.shows_structure, ..view.read(cx).look(cx) },
            None => self.look.clone(),
        }
    }

    fn query(&self) -> Option<&Entity<QueryTab>> {
        match &self.opened.as_ref()?.view {
            View::Query { view, .. } => Some(view),
            _ => None,
        }
    }

    fn table(&self) -> Option<&Entity<TableView>> {
        match &self.opened.as_ref()?.view {
            View::Table { data, .. } => data.as_ref().map(|open| &open.view),
            _ => None,
        }
    }

    /// Whether closing the tab would lose edited rows.
    fn has_changes(&self, cx: &App) -> bool {
        self.table().is_some_and(|view| view.read(cx).has_changes(cx))
    }

    /// Keeps only what it takes to open it again.
    fn put_away(&mut self, cx: &App) {
        if let About::Query(query) = &self.about {
            self.about = About::Query(self.current_text(query, cx));
        }
        self.look = self.current_look(cx);
        self.opened = None;
    }
}

/// Lets the keys for tabs work wherever the focus is, and also when nothing has it. An open dialog comes first.
pub fn listen_to_tab_keys(
    window: &Window,
    cx: &mut App,
    workbench: impl Fn(&App) -> Option<Entity<Workbench>> + 'static,
) {
    type Act<A> = fn(&mut Workbench, &A, &mut Window, &mut Context<Workbench>);
    type Find = Rc<dyn Fn(&App) -> Option<Entity<Workbench>>>;
    fn on<A: Action + Clone>(window: AnyWindowHandle, find: &Find, cx: &mut App, act: Act<A>) {
        let find = find.clone();
        cx.on_action(move |action: &A, cx| {
            let (find, action) = (find.clone(), action.clone());
            // The window is busy with the key press until this returns.
            cx.defer(move |cx| {
                _ = window.update(cx, |_, window, cx| {
                    let workbench = find(cx).filter(|_| !window.has_active_dialog(cx));
                    if let Some(workbench) = workbench {
                        workbench.update(cx, |workbench, cx| act(workbench, &action, window, cx));
                    }
                });
            });
        });
    }
    let (window, find): (_, Find) = (window.window_handle(), Rc::new(workbench));
    on::<NewQuery>(window, &find, cx, |workbench, _, window, cx| {
        workbench.new_query(&workbench.current_database().to_owned(), window, cx);
    });
    on::<AskAssistant>(window, &find, cx, |workbench, _, window, cx| workbench.focus_assistant(window, cx));
    on::<CloseTab>(window, &find, cx, |workbench, _, window, cx| {
        workbench.close(workbench.current, window, cx);
    });
    on::<ReopenTab>(window, &find, cx, |workbench, _, window, cx| workbench.reopen(window, cx));
    on::<NextTab>(window, &find, cx, |workbench, _, window, cx| workbench.step(1, window, cx));
    on::<PreviousTab>(window, &find, cx, |workbench, _, window, cx| {
        workbench.step(workbench.tabs.len().saturating_sub(1), window, cx);
    });
    on::<GoToTab>(window, &find, cx, |workbench, GoToTab(index), window, cx| {
        let index = if *index == LAST_TAB { workbench.tabs.len().saturating_sub(1) } else { *index };
        if index < workbench.tabs.len() {
            workbench.show(index, window, cx);
            workbench.scroll.scroll_to_item(index);
        }
    });
}

impl Render for Workbench {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = div().flex_1().min_h_0().child(self.render_current(cx));
        v_flex().size_full().track_focus(&self.focus).child(content)
    }
}
