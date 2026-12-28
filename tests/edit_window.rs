//! Edits a table in the real window, without showing it: `cargo test --features driver --test edit_window`
//! with `SWALE_TEST_POSTGRES` set to a server that the test may create a database on.
#![cfg(feature = "driver")]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ClipboardItem, ElementId, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, Role, TestAppContext, Window, WindowHandle,
    base::{
        Root,
        test_support::{snapshots, texts},
    },
    point, px, size,
    test::{ClickOptions, TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    connections::{Connection, ConnectionStore, Environment},
    db::Server,
    guard::Approval,
    secrets,
    view::Workspace,
};
use tokio_postgres::NoTls;

struct Screen<'a> {
    window: WindowHandle<Root>,
    cx: &'a mut TestAppContext,
}

impl Screen<'_> {
    fn act(&mut self, action: impl FnOnce(&mut Window, &mut App)) {
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                action(window, cx);
            })
            .unwrap();
        self.cx.run_until_parked();
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        self.act(|window, cx| window.click(id, cx));
    }

    /// A row of the tree, by its name.
    fn open(&mut self, name: &str) {
        self.wait_for(name);
        self.act(|window, cx| {
            let rows = window.find_all_by_role(Role::TreeItem);
            let row = rows.iter().find(|row| row.label() == Some(name)).expect("the row is in the tree");
            let Some(&ElementId::Integer(index)) = row.path().last() else {
                panic!("a row without a number")
            };
            window.click(("tree-row", index as usize), cx);
        });
    }

    fn open_query(&mut self) {
        self.click("pages");
        self.act(|window, cx| {
            let items = window.find_all_by_role(Role::MenuItem);
            let item =
                items.iter().find(|item| item.label() == Some("New query")).expect("a page for queries");
            let id = item.path().last().unwrap().clone();
            window.within("popup-menu").click(id, cx);
        });
    }

    fn double_click(&mut self, id: impl Into<ElementId>) {
        self.act(|window, cx| window.double_click(id, cx));
    }

    fn press(&mut self, key: &str) {
        self.act(|window, cx| window.press(key, cx));
    }

    fn toggle_row_form(&mut self) {
        if cfg!(target_os = "macos") {
            self.press("secondary-shift-i");
        } else {
            // In a debug build elsewhere, the inspector of gpui takes these keys.
            self.click("show-row-form");
        }
    }

    fn input(&mut self, text: &str) {
        self.act(|window, cx| window.input(text, cx));
    }

    fn has(&mut self, id: impl Into<ElementId>) -> bool {
        let mut is_found = false;
        self.act(|window, _| is_found = window.try_find(id).is_some());
        is_found
    }

    fn shows(&mut self, wanted: &str) -> bool {
        self.all_text().contains(wanted)
    }

    fn all_text(&mut self) -> String {
        let mut all = String::new();
        self.act(|window, _| {
            let shown = texts(window);
            let labels = snapshots(window);
            let labels = labels.iter().flat_map(|element| [element.label(), element.value()]).flatten();
            for text in shown.iter().map(|text| text.text()).chain(labels) {
                all.push_str(text);
                all.push('\n');
            }
        });
        all
    }

    /// The work happens on tokio's threads, which the test's clock does not control.
    fn wait_for(&mut self, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.shows(wanted) {
            assert!(Instant::now() < deadline, "no {wanted:?} on screen, only:\n{}", self.all_text());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Its row and column.
    fn selected_cell(&mut self) -> Option<(u64, u64)> {
        let mut selected = None;
        self.act(|window, _| {
            let cells = window.find_all_by_role(Role::GridCell);
            let cell = cells.iter().find(|cell| cell.selected() == Some(true));
            if let Some(ElementId::NamedInteger(_, place)) = cell.and_then(|cell| cell.path().last()) {
                selected = Some((place >> 32, place & 0xffff_ffff));
            }
        });
        selected
    }

    fn has_changes(&mut self) -> bool {
        self.has("discard-changes")
    }
}

/// How the kit names a cell.
fn cell(row: u64, column: u64) -> ElementId {
    ("table-cell", (row << 32) | column).into()
}

/// A database that needs no server. Its folder goes when the test ends.
struct SqliteFile {
    folder: std::path::PathBuf,
}

impl SqliteFile {
    fn create(name: &str, setup: &str) -> (Self, String) {
        let folder = std::env::temp_dir().join(format!("swale-file-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let this = Self { folder };
        this.open().execute_batch(setup).unwrap();
        let url = swale::connection_url::ConnectionUrl::of_file(&this.path()).unwrap().to_url().unwrap();
        (this, url)
    }

    fn path(&self) -> std::path::PathBuf {
        self.folder.join("test.db")
    }

    fn open(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.path()).unwrap()
    }
}

impl Drop for SqliteFile {
    fn drop(&mut self) {
        _ = std::fs::remove_dir_all(&self.folder);
    }
}

struct Database {
    runtime: tokio::runtime::Runtime,
    client: tokio_postgres::Client,
}

impl Database {
    /// None without a server to test on.
    fn create(name: &str, setup: &str) -> Option<(Self, String)> {
        let Ok(server_url) = std::env::var("SWALE_TEST_POSTGRES") else {
            eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
            return None;
        };
        let mut url = url::Url::parse(&server_url).unwrap();
        url.set_path(name);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let client = runtime.block_on(async {
            let connect = async |url: &str| {
                let (client, connection) = tokio_postgres::connect(url, NoTls).await.unwrap();
                tokio::spawn(connection);
                client
            };
            let server = connect(&server_url).await;
            server.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
            server.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
            connect(url.as_str()).await
        });
        let database = Self { runtime, client };
        database.run(setup);
        Some((database, url.into()))
    }

    fn run(&self, sql: &str) {
        self.runtime.block_on(self.client.batch_execute(sql)).unwrap();
    }

    fn value(&self, sql: &str) -> Option<String> {
        self.runtime.block_on(self.client.query_one(sql, &[])).unwrap().get(0)
    }
}

/// Opens the first table of the database.
fn open_database<'a>(name: &str, awaited: &str, url: String, cx: &'a mut TestAppContext) -> Screen<'a> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    let folder = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
    let store = ConnectionStore::in_folder(folder.clone());
    // Never in the keychain or among the records of whoever runs this.
    secrets::keep_in_memory();
    static OWN_DATA: std::sync::Once = std::sync::Once::new();
    OWN_DATA.call_once(|| {
        let data = std::env::temp_dir().join(format!("swale-edit-window-data-{}", std::process::id()));
        // Before any other thread of this program reads it.
        unsafe { std::env::set_var("SWALE_DATA_DIR", data) };
    });
    let (url, credentials) = secrets::split_url(&url).unwrap();
    let connection =
        Connection { environment: Some(Environment::Staging), ..Connection::new("Test".into(), url) };
    secrets::save(&connection, &credentials).unwrap();
    store.save(&[connection]).unwrap();
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        Root::new(workspace, window, cx)
    });
    let mut screen = Screen { window, cx };
    screen.wait_for(awaited);
    std::fs::remove_dir_all(folder).unwrap();
    screen
}

const ITEMS: &str = "
    CREATE TABLE items (
        id serial PRIMARY KEY, name text NOT NULL, note text, data jsonb, seen int NOT NULL DEFAULT 7);
    INSERT INTO items (name, note, data) VALUES
        ('one', NULL, '{\"a\": 1}'), ('two', repeat('long ', 200), NULL), ('three', 'third', NULL);
    CREATE VIEW names AS SELECT name FROM items";

#[gpui_kit::test]
async fn edits_adds_and_deletes_rows(cx: &mut TestAppContext) {
    let Some((database, url)) = Database::create("swale_edit_window", ITEMS) else { return };
    let mut screen = open_database("swale-edit-window", "items", url, cx);
    screen.open("items");
    screen.wait_for("3 rows");
    const NAME: u64 = 1;
    const NOTE: u64 = 2;
    const DATA: u64 = 3;

    // Escape forgets, and leaving an untouched NULL keeps it NULL.
    screen.double_click(cell(0, NAME));
    screen.input("wrong");
    screen.press("escape");
    assert!(!screen.shows("wrong") && !screen.has_changes());
    screen.double_click(cell(0, NOTE));
    screen.press("enter");
    assert!(!screen.has_changes(), "an untouched NULL became empty text");

    // Enter opens the selected cell, Tab keeps it and opens the next one.
    screen.click(cell(0, NAME));
    // Typing on a selected cell replaces its value, and the first letter is not lost or doubled.
    screen.input("xyz");
    screen.press("enter");
    assert!(screen.shows("xyz") && !screen.shows("xxyz") && screen.shows("1 change, not saved"));
    screen.press("enter");
    screen.input("O'ne ğ");
    screen.press("tab");
    screen.input("noted");
    screen.press("enter");
    assert!(screen.shows("O'ne ğ") && screen.shows("noted") && screen.shows("1 change, not saved"));
    assert_eq!(
        database.value("SELECT name FROM items WHERE id = 1").as_deref(),
        Some("one"),
        "saved too early"
    );

    // A long value opens whole. Applying it untouched is no change.
    screen.double_click(cell(1, NOTE));
    screen.wait_for("Apply");
    screen.click("value-apply");
    assert!(screen.shows("1 change, not saved"));
    screen.double_click(cell(1, NOTE));
    screen.wait_for("Apply");
    screen.press("secondary-down");
    screen.input("end");
    screen.press("secondary-enter");
    assert!(!screen.shows("Apply") && screen.shows("2 changes"));

    // A new row starts at the first value the server does not fill in.
    screen.click("add-row");
    screen.press("enter");
    screen.input("four");
    screen.press("enter");
    // The new row moved the others down by one.
    screen.click(cell(3, NAME));
    screen.press("secondary-backspace");
    assert!(screen.shows("4 changes"));

    screen.press("secondary-s");
    screen.wait_for("Review what will be destroyed");
    // Enter is for typing, so it must not save. A deletion needs the name of the table.
    screen.press("enter");
    assert!(!screen.shows("Saved") && screen.shows("4 changes"));
    screen.click("save-changes");
    screen.wait_for("Type items to confirm");
    screen.click("confirm-change");
    assert!(!screen.shows("Saved") && screen.shows("4 changes"), "saved without the name");
    screen.click("destroyed-name");
    screen.input("items");
    screen.click("confirm-change");
    screen.wait_for("Saved 4 changes");
    assert!(!screen.has_changes());
    let saved = database.value(
        "SELECT string_agg(concat_ws('/', id, name, right(note, 8), length(note), seen), ' ' ORDER BY id) FROM items",
    );
    assert_eq!(saved.as_deref(), Some("1/O'ne ğ/noted/5/7 2/two/long end/1003/7 4/four/7"));
    assert!(screen.shows("3 rows"), "the grid shows what was saved");

    // Someone else was faster. The edit stays, and the reason is shown.
    screen.double_click(cell(1, NAME));
    screen.input("mine");
    screen.press("enter");
    database.run("UPDATE items SET name = 'theirs' WHERE id = 1");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    // A person's own edit of one row takes one review, without typing a name, and Enter does not confirm it.
    assert!(!screen.has("accept-loss"), "a small edit is warned about first");
    assert!(!screen.has("destroyed-name"), "a small edit asks for a name");
    screen.press("enter");
    assert!(!screen.has("confirm-change") && screen.shows("1 change, not saved"), "Enter only cancels");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("name is now theirs");
    assert!(screen.shows("1 change, not saved") && screen.shows("mine"));

    // Reloading asks before it loses the change.
    screen.click("reload-table");
    assert!(screen.has("ok"), "nothing asked before the change was lost");
    screen.click("cancel");
    assert!(screen.shows("mine"));
    screen.click("reload-table");
    screen.click("ok");
    screen.wait_for("theirs");
    assert!(!screen.shows("mine") && !screen.has_changes());

    // What was saved goes back with the button beside the notice, after the usual review.
    let names = "SELECT string_agg(name, ' ' ORDER BY id) FROM items";
    let before = database.value(names).unwrap();
    screen.double_click(cell(1, NAME));
    screen.input("wrong");
    screen.press("enter");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 1 change");
    let saved = database.value(names).unwrap();
    assert!(saved.contains("wrong"), "{saved}");
    screen.click("undo-saved");
    screen.wait_for("Run change");
    assert_eq!(database.value(names).unwrap(), saved, "undone before the person said yes");
    screen.click("confirm-change");
    screen.wait_for("Undid 1 change");
    assert_eq!(database.value(names).unwrap(), before);
    // The table that was open reads its rows again.
    screen.press("secondary-w");
    screen.wait_for("3 rows");
    assert!(screen.shows("theirs") && !screen.shows("wrong"));

    // JSON opens in the larger editor.
    screen.wait_for("3 rows");
    screen.double_click(cell(1, DATA));
    screen.wait_for("Apply");
    screen.press("escape");

    // Several rows at once, from their left edge. The first pixels of it belong to the sidebar's handle.
    let left_edge = ClickOptions::new().with_offset(point(px(9.), px(10.)));
    let extending = left_edge.with_modifiers(Modifiers::shift());
    screen.act(|window, cx| window.click_with_options(("row", 0_usize), left_edge, cx));
    screen.act(|window, cx| window.click_with_options(("row", 2_usize), extending, cx));
    screen.press("secondary-backspace");
    screen.wait_for("3 changes");
    screen.click("discard-changes");
    assert!(!screen.has_changes());

    // The menu is about the cell under the pointer, not the selected one.
    screen.act(|window, cx| window.right_click(cell(2, NOTE), cx));
    screen.wait_for("Duplicate row");
    screen.press("escape");
}

#[gpui_kit::test]
async fn a_view_is_read_only_and_says_why(cx: &mut TestAppContext) {
    let Some((_database, url)) = Database::create("swale_edit_window_view", ITEMS) else { return };
    let mut screen = open_database("swale-edit-window-view", "items", url, cx);
    screen.open("names");
    screen.wait_for("3 rows");
    assert!(!screen.has("add-row") && screen.shows("Read only"));
    screen.double_click(cell(0, 0));
    assert!(!screen.has("cell-input"));
    screen.wait_for("view");
}

#[gpui_kit::test]
async fn a_typed_change_needs_a_second_press(cx: &mut TestAppContext) {
    let Some((database, url)) = Database::create("swale_edit_window_query", ITEMS) else { return };
    let mut screen = open_database("swale-edit-window-query", "items", url, cx);
    screen.open_query();
    screen.input("update items set seen = 8 where id < 3");
    screen.press("secondary-enter");
    // The review opened by itself, and leaving it runs nothing.
    screen.wait_for("Review what will be destroyed");
    screen.press("escape");
    screen.wait_for("Run and change data");
    assert_eq!(database.value("SELECT sum(seen)::text FROM items").as_deref(), Some("21"));

    // The button is only for the statement that was refused.
    screen.press("space");
    screen.input("or true");
    assert!(!screen.shows("Run and change data"));
    screen.press("secondary-enter");
    // There is a way back, so nothing warns of a loss first.
    screen.wait_for("Review what will be destroyed");
    screen.click("destroyed-name");
    screen.input("swale_edit_window_query");
    screen.click("confirm-change");
    screen.wait_for("3 rows changed");
    assert_eq!(database.value("SELECT sum(seen)::text FROM items").as_deref(), Some("24"));
}

#[gpui_kit::test]
async fn exports_a_table_and_an_answer(cx: &mut TestAppContext) {
    let Some((_database, url)) = Database::create("swale_edit_window_export", ITEMS) else { return };
    let mut screen = open_database("swale-edit-window-export", "items", url, cx);
    screen.open("items");
    screen.wait_for("3 rows");
    let path = std::env::temp_dir().join(format!("swale-export-{}.csv", std::process::id()));
    let export = |screen: &mut Screen| {
        screen.click("export");
        screen.press("down");
        screen.press("enter");
        screen.cx.simulate_new_path_selection(|_| Some(path.clone()));
        screen.wait_for("Exported 3 rows\n");
        let content = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        content
    };
    let content = export(&mut screen);
    assert!(content.contains(&"long ".repeat(200)), "{content}");
    screen.open_query();
    screen.input("select id, note from items order by id");
    screen.press("secondary-enter");
    screen.wait_for("third");
    let content = export(&mut screen);
    assert_eq!(content, format!("id,note\r\n1,\r\n2,{}\r\n3,third\r\n", "long ".repeat(200)));
}

/// Selecting alone would leave the cell off screen, where nobody sees what is typed.
#[gpui_kit::test]
async fn follows_the_cell_to_where_it_is(cx: &mut TestAppContext) {
    let columns: Vec<String> = (1..30).map(|number| format!("column_{number} text")).collect();
    let setup = format!(
        "CREATE TABLE items (id int PRIMARY KEY, {}); INSERT INTO items SELECT generate_series(1, 150)",
        columns.join(", ")
    );
    let Some((_database, url)) = Database::create("swale_edit_window_wide", &setup) else { return };
    let mut screen = open_database("swale-edit-window-wide", "items", url, cx);
    screen.open("items");
    screen.wait_for("150 rows");
    screen.click(cell(0, 1));
    screen.press("secondary-down");
    screen.press("secondary-right");
    assert!(screen.has(cell(149, 29)) && !screen.has(cell(0, 29)));
    screen.press("secondary-n");
    assert!(screen.has(cell(0, 0)) && !screen.has(cell(149, 0)));
    screen.press("enter");
    for _ in 0..29 {
        screen.press("tab");
    }
    assert!(screen.has("cell-input") && screen.has(cell(0, 29)));
}

/// Every key of the section Table in docs/SHORTCUTS.md.
#[gpui_kit::test]
async fn works_without_a_mouse(cx: &mut TestAppContext) {
    let Some((database, url)) = Database::create("swale_edit_window_keys", ITEMS) else { return };
    let mut screen = open_database("swale-edit-window-keys", "items", url, cx);
    screen.open("items");
    screen.wait_for("3 rows");

    // To the edges.
    screen.click(cell(1, 1));
    screen.press("secondary-down");
    screen.press("secondary-right");
    assert_eq!(screen.selected_cell(), Some((2, 4)));
    screen.press("secondary-up");
    screen.press("secondary-left");
    assert_eq!(screen.selected_cell(), Some((0, 0)));
    screen.press("pagedown");
    assert_eq!(screen.selected_cell(), Some((2, 0)));
    screen.press("pageup");

    // Space shows the whole value, but types a space where text is typed.
    screen.click(cell(1, 2));
    screen.press("space");
    screen.wait_for("Apply");
    screen.press("escape");
    assert!(!screen.shows("Apply"));
    screen.press("secondary-left");
    assert_eq!(screen.selected_cell(), Some((1, 0)), "the keys go to the table again");
    screen.click(cell(0, 1));
    screen.press("enter");
    screen.input("one");
    screen.press("space");
    assert!(!screen.shows("Apply"), "a space in a cell opened the value");
    screen.press("escape");

    // Back and forth over an edit, a new row and a deletion. None of them reaches the server.
    screen.press("enter");
    screen.input("renamed");
    screen.press("enter");
    screen.press("secondary-n");
    assert!(screen.shows("2 changes"));
    screen.click(cell(3, 1));
    screen.press("secondary-backspace");
    assert!(screen.shows("3 changes"));
    screen.press("secondary-z");
    screen.press("secondary-z");
    assert!(screen.shows("1 change, not saved") && screen.shows("renamed"));
    screen.press("secondary-z");
    assert!(!screen.has_changes() && !screen.shows("renamed"));
    for _ in 0..3 {
        screen.press("secondary-shift-z");
    }
    assert!(screen.shows("3 changes"));
    screen.press("secondary-shift-z");
    assert!(screen.shows("3 changes") && !screen.has("confirm-change"));
    assert_eq!(
        database.value("SELECT string_agg(name, ' ' ORDER BY id) FROM items").as_deref(),
        Some("one two three")
    );
    screen.press("secondary-s");
    screen.wait_for("Review what will be destroyed");
    screen.press("escape");
    assert!(!screen.has("accept-loss") && !screen.has("confirm-change") && screen.shows("3 changes"));
    screen.click("discard-changes");

    // The filter, where the keys of the table are only text.
    screen.click(cell(0, 0));
    screen.press("secondary-f");
    screen.input("id = 2 ");
    screen.press("space");
    screen.press("enter");
    screen.wait_for("1 row\n");

    // The ending decides about the format.
    let path = std::env::temp_dir().join(format!("swale-export-{}.json", std::process::id()));
    screen.press("secondary-shift-s");
    screen.cx.simulate_new_path_selection(|_| Some(path.clone()));
    screen.wait_for("Exported 1 row\n");
    let content = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(content.starts_with("[\n{\"id\":2,"), "{content}");
}

#[gpui_kit::test]
async fn opens_the_row_that_a_foreign_key_points_to(cx: &mut TestAppContext) {
    const SETUP: &str = "
        CREATE TABLE customers (tenant int, \"Id\" text, name text, PRIMARY KEY (tenant, \"Id\"));
        INSERT INTO customers VALUES (1, 'o''ne', 'Ada'), (1, 'two', 'Bob'), (2, 'two', 'Cem');
        CREATE TABLE orders (
            id int PRIMARY KEY, tenant int, customer text, note text,
            FOREIGN KEY (tenant, customer) REFERENCES customers);
        INSERT INTO orders VALUES (1, 1, 'o''ne', 'x'), (2, 2, 'two', 'y'), (3, 1, NULL, 'z')";
    const CUSTOMER: u64 = 2;
    let Some((_database, url)) = Database::create("swale_edit_window_links", SETUP) else { return };
    let mut screen = open_database("swale-edit-window-links", "customers", url, cx);
    screen.open("orders");
    screen.wait_for("3 rows");

    let deadline = Instant::now() + Duration::from_secs(20);
    // The links arrive a little after the rows.
    while !screen.shows("Ada") {
        assert!(Instant::now() < deadline, "the other table did not open:\n{}", screen.all_text());
        if screen.shows("3 rows") {
            screen.act(|window, cx| {
                let follow = ClickOptions::new().with_modifiers(Modifiers::secondary_key(cx));
                window.click_with_options(cell(0, CUSTOMER), follow, cx);
            });
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    screen.wait_for("1 row\n");
    assert!(!screen.shows("Bob") && screen.shows("\"tenant\" = '1' AND \"Id\" = 'o''ne'"));

    // The menu has the same, and a key that is not whole leads nowhere.
    screen.open("orders");
    screen.wait_for("3 rows");
    screen.act(|window, cx| window.right_click(cell(2, CUSTOMER), cx));
    screen.wait_for("Copy as JSON");
    assert!(!screen.shows("Open row in"));
    screen.press("escape");
    // Waits until the links are there.
    while !screen.shows("Open row in customers") {
        assert!(Instant::now() < deadline, "no way to the other row in the menu");
        screen.press("escape");
        screen.act(|window, cx| window.right_click(cell(1, CUSTOMER), cx));
    }
    screen.press("down");
    screen.press("enter");
    screen.wait_for("Cem");
    screen.wait_for("1 row\n");
}

const PEOPLE: &str = "
    CREATE TABLE people (id INTEGER PRIMARY KEY, city TEXT, note TEXT);
    INSERT INTO people VALUES (1, 'Izmir', 'a'), (2, 'Rome', NULL), (3, 'Izmir', NULL), (4, 'Oslo', 'b')";

impl Screen<'_> {
    /// Picks from the menu that is open.
    fn pick(&mut self, label: &str) {
        self.wait_for(label);
        self.act(|window, cx| {
            let items = window.find_all_by_role(Role::MenuItem);
            let item = items.iter().find(|item| item.label() == Some(label)).expect("an item of the menu");
            let id = item.path().last().unwrap().clone();
            window.within("popup-menu").click(id, cx);
        });
    }
}

#[gpui_kit::test]
async fn filters_by_picked_columns(cx: &mut TestAppContext) {
    let (_file, url) = SqliteFile::create("filters", PEOPLE);
    let mut screen = open_database("swale-filters", "people", url, cx);
    screen.open("people");
    screen.wait_for("4 rows");
    const CITY: u64 = 1;

    // From a cell, then a second one next to it. Both have to hold.
    screen.act(|window, cx| window.right_click(cell(0, CITY), cx));
    screen.pick("Show only rows with this value");
    screen.wait_for("2 rows");
    screen.click("add-filter");
    screen.input("3");
    assert!(screen.shows("2 rows"), "it filtered while it was typed");
    screen.press("enter");
    screen.wait_for("1 row");

    // Next to the typed one.
    screen.click(("filter-remove", 1_usize));
    screen.wait_for("2 rows");
    screen.click("filter");
    screen.input("note IS NOT NULL");
    screen.press("enter");
    screen.wait_for("1 row");
    screen.click(("filter-operator", 0_usize));
    screen.pick("is not");
    // Rome has no note, so only Oslo is left.
    screen.wait_for("Oslo");
    screen.click(("filter-remove", 0_usize));
    screen.wait_for("2 rows");
    assert!(!screen.has("filter-remove"));
}

#[gpui_kit::test]
async fn copies_rows_and_pastes_new_ones(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create("copying", PEOPLE);
    file.open()
        .execute("UPDATE people SET note = replace(hex(zeroblob(400)), '0', 'x') WHERE id = 1", [])
        .unwrap();
    let mut screen = open_database("swale-copying", "people", url, cx);
    screen.open("people");
    screen.wait_for("4 rows");
    const CITY: u64 = 1;
    let copied = |screen: &mut Screen, wanted: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut text = String::new();
            screen.act(|_, cx| {
                text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default()
            });
            if text == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "copied {text:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // The cell only shows the start of the note.
    let long_note = "x".repeat(800);
    screen.act(|window, cx| window.right_click(cell(0, CITY), cx));
    screen.pick("Copy as CSV");
    copied(&mut screen, &format!("id,city,note\r\n1,Izmir,{long_note}\r\n"));

    let extending = ClickOptions::new().with_modifiers(Modifiers::shift());
    screen.click(cell(1, CITY));
    screen.act(|window, cx| window.click_with_options(cell(3, CITY), extending, cx));
    screen.press("secondary-c");
    copied(&mut screen, "2\tRome\t\n3\tIzmir\t\n4\tOslo\tb");
    screen.act(|window, cx| window.right_click(cell(3, CITY), cx));
    screen.pick("Copy as INSERT");
    screen.act(|_, cx| {
        let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap();
        assert!(
            text.contains(r#"INSERT INTO "main"."people" ("id", "city", "note") VALUES ('4', 'Oslo', 'b');"#),
            "{text}"
        );
    });

    // Pasted rows are only saved after the review.
    screen.act(|_, cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "city\tnote\r\nBonn\t\r\nKiel\tk\r\n".into(),
        ))
    });
    screen.click(cell(0, CITY));
    screen.press("secondary-v");
    screen.wait_for("2 changes, not saved");
    let count =
        || file.open().query_row("SELECT count(*) FROM people", [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(count(), 4);
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 2 changes");
    assert_eq!(count(), 6);
    assert!(screen.has("undo-saved"));
    // One value goes into the cell.
    screen.act(|_, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("Berlin".into())));
    screen.click(cell(1, CITY));
    screen.press("secondary-v");
    screen.wait_for("1 change, not saved");
    assert!(screen.shows("Berlin"));
}

#[gpui_kit::test]
async fn gives_many_cells_one_value_and_finds_rows(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create("many", PEOPLE);
    let mut screen = open_database("swale-many", "people", url, cx);
    screen.open("people");
    screen.wait_for("4 rows");
    const CITY: u64 = 1;
    screen.click(cell(0, CITY));
    screen.press("secondary-shift-f");
    screen.input("OSL");
    screen.press("enter");
    assert_eq!(screen.selected_cell(), Some((3, CITY)));
    screen.press("secondary-a");
    screen.input("izmir");
    screen.press("enter");
    assert_eq!(screen.selected_cell(), Some((0, CITY)), "it starts over at the end");
    screen.press("shift-enter");
    assert_eq!(screen.selected_cell(), Some((2, CITY)));
    screen.press("secondary-a");
    screen.input("nowhere");
    screen.press("enter");
    screen.wait_for("Not in the loaded rows");
    screen.press("escape");
    assert!(!screen.has("find"));

    let extending = ClickOptions::new().with_modifiers(Modifiers::shift());
    screen.click(cell(1, CITY));
    screen.act(|window, cx| window.click_with_options(cell(3, CITY), extending, cx));
    screen.act(|window, cx| window.right_click(cell(1, CITY), cx));
    screen.pick("Edit 3 values");
    screen.wait_for("3 rows");
    screen.press("secondary-a");
    screen.input("Bonn");
    screen.press("enter");
    screen.wait_for("3 changes, not saved");
    // One step gave it to all of them, so one step takes it back.
    screen.press("secondary-z");
    assert!(!screen.has_changes());
    screen.press("secondary-shift-z");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 3 changes");
    let count = file
        .open()
        .query_row("SELECT count(*) FROM people WHERE city = 'Bonn'", [], |row| row.get::<_, i64>(0));
    assert_eq!(count.unwrap(), 3);
}

#[gpui_kit::test]
async fn shows_a_row_as_a_form(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create(
        "form",
        "CREATE TABLE parts (id INTEGER PRIMARY KEY, about TEXT, photo BLOB);
         INSERT INTO parts VALUES (1, '{\"b\":1.10,\"a\":[]}', x'89504e470d0a1a0a'), (2, 'plain', NULL)",
    );
    let mut screen = open_database("swale-form", "parts", url, cx);
    screen.open("parts");
    screen.wait_for("2 rows");
    screen.click("show-row-form");
    assert!(!screen.has(("row-value", 1_usize)), "no row is selected yet");
    screen.click(cell(0, 0));
    screen.click(("row-value", 1_usize));
    screen.click("value-format");
    screen.click("value-apply");
    screen.wait_for("1 change, not saved");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 1 change");
    let about = file.open().query_row("SELECT about FROM parts WHERE id = 1", [], |row| row.get(0));
    let about: String = about.unwrap();
    assert!(about.contains("\"b\": 1.10") && about.contains('\n'), "{about}");
    // Bytes open too, with their picture. The form follows the selected cell.
    screen.click(("row-value", 2_usize));
    screen.wait_for("0x89504e470d0a1a0a");
    screen.click("value-cancel");
    screen.click(cell(1, 0));
    screen.click(("row-value", 1_usize));
    assert!(!screen.has("value-format"), "plain text has no format");
}

#[gpui_kit::test]
async fn hides_and_pins_columns(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create("columns", PEOPLE);
    let mut screen = open_database("swale-columns", "people", url, cx);
    screen.open("people");
    screen.wait_for("4 rows");
    screen.click("columns");
    screen.pick("city");
    let headers = |screen: &mut Screen| {
        let mut names = Vec::new();
        screen.act(|window, _| {
            let found = window.find_all_by_role(Role::ColumnHeader);
            names = found.iter().filter_map(|header| header.label().map(str::to_owned)).collect();
        });
        names
    };
    let shown = headers(&mut screen);
    assert!(!shown.iter().any(|name| name.contains("city")), "{shown:?}");
    // What is typed goes into the column on screen, not the one that used to be there.
    screen.double_click(cell(0, 1));
    screen.press("secondary-a");
    screen.input("changed");
    screen.press("enter");
    screen.act(|window, cx| window.right_click(("col-header", 1_usize), cx));
    screen.pick("Pin to the left");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 1 change");
    let row = "SELECT city || ' ' || note FROM people WHERE id = 1";
    let row: String = file.open().query_row(row, [], |row| row.get(0)).unwrap();
    assert_eq!(row, "Izmir changed");
}

#[gpui_kit::test]
async fn writes_a_statement_for_all_rows_and_does_not_run_it(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create("all-rows", PEOPLE);
    let mut screen = open_database("swale-all-rows", "people", url, cx);
    for (label, start) in [
        ("Change in all rows…", r#"UPDATE "main"."people""#),
        ("Delete all rows…", r#"DELETE FROM "main"."people""#),
    ] {
        screen.open("people");
        screen.wait_for("rows");
        if label.starts_with("Change") {
            screen.act(|window, cx| window.right_click(cell(0, 1), cx));
            screen.pick("Show only rows with this value");
            screen.wait_for("2 rows");
        }
        screen.act(|window, cx| window.right_click(("col-header", 1_usize), cx));
        screen.pick(label);
        screen.wait_for(start);
        let text = screen.all_text();
        let statement = &text[text.find(start).unwrap()..];
        assert!(statement.contains("WHERE") && statement.contains("'Izmir'"), "{statement}");
    }
    let rows = "SELECT count(*) || group_concat(city) FROM people";
    let rows: String = file.open().query_row(rows, [], |row| row.get(0)).unwrap();
    assert_eq!(rows, "4Izmir,Rome,Izmir,Oslo");
}

#[gpui_kit::test]
async fn one_review_is_enough_for_a_run_of_several_statements(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create("run-all", PEOPLE);
    let mut screen = open_database("swale-run-all", "people", url, cx);
    screen.open_query();
    screen.input(
        "select 1; delete from people where id = 1; select 2; update people set city = 'Bern' where id = 2; \
         create table towns (name text); insert into towns values ('Bern')",
    );
    screen.press("secondary-shift-enter");
    let cities = || -> String {
        let cities = "SELECT count(*) || group_concat(city) FROM people";
        file.open().query_row(cities, [], |row| row.get(0)).unwrap()
    };
    // Not all of them can be undone, so there is a warning first.
    screen.wait_for("This cannot be undone");
    screen.click("accept-loss");
    screen.wait_for("Review what will be destroyed");
    let shown = screen.all_text();
    assert!(shown.contains("id = 1") && shown.contains("Bern") && shown.contains("towns"), "{shown}");
    assert_eq!(cities(), "4Izmir,Rome,Izmir,Oslo");
    screen.click("destroyed-name");
    screen.input("Test");
    screen.click("confirm-change");
    let deadline = Instant::now() + Duration::from_secs(10);
    let towns = || file.open().query_row("SELECT name FROM towns", [], |row| row.get::<_, String>(0));
    while towns().is_err() {
        assert!(!screen.has("confirm-change"), "it asked again");
        assert!(Instant::now() < deadline, "the last statement did not run");
    }
    assert_eq!(cities(), "3Bern,Izmir,Oslo");
}

#[gpui_kit::test]
async fn a_few_keys_change_a_value(cx: &mut TestAppContext) {
    // One value is called NULL, which is not the same as no value.
    let Some((database, url)) = Database::create(
        "swale_edit_keys",
        "CREATE TYPE mood AS ENUM ('hungry', 'happy', 'NULL', 'calm');
         CREATE TABLE people (id int PRIMARY KEY, active boolean, mood mood NOT NULL, next mood, born date);
         INSERT INTO people SELECT n, true, 'calm', 'calm', '2020-02-03' FROM generate_series(1, 3) n",
    ) else {
        return;
    };
    let mut screen = open_database("swale-keys", "people", url, cx);
    screen.open("people");
    screen.wait_for("3 rows");
    const ACTIVE: u64 = 1;
    const MOOD: u64 = 2;
    const NEXT: u64 = 3;
    const BORN: u64 = 4;
    let offered = |screen: &mut Screen| {
        let mut labels = Vec::new();
        screen.act(|window, _| {
            let items = window.find_all_by_role(Role::MenuItem);
            labels = items.iter().filter_map(|item| item.label().map(str::to_owned)).collect();
        });
        labels
    };
    // One letter is enough for true or false.
    screen.click(cell(1, ACTIVE));
    screen.input("f");
    screen.wait_for("1 change, not saved");
    // Two values begin with an h, so there is a list, in the order of the type.
    screen.click(cell(1, MOOD));
    screen.input("h");
    assert_eq!(offered(&mut screen), ["hungry", "happy", "NULL", "calm"], "this column needs a value");
    screen.pick("happy");
    // The menu of the cell leads to the same list, which ends with NULL here.
    screen.act(|window, cx| window.right_click(cell(1, NEXT), cx));
    screen.pick("Edit value");
    assert_eq!(offered(&mut screen), ["hungry", "happy", "NULL", "calm", "NULL"]);
    screen.act(|window, cx| {
        let items = window.find_all_by_role(Role::MenuItem);
        let id = items.last().unwrap().path().last().unwrap().clone();
        window.within("popup-menu").click(id, cx);
    });
    screen.double_click(cell(1, BORN));
    screen.wait_for("February");
    screen.press("escape");
    screen.press("backspace");
    // A column that needs a value says so.
    screen.click(cell(0, MOOD));
    screen.press("backspace");
    screen.wait_for("mood does not accept NULL.");
    screen.click(cell(1, BORN));
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 1 change");
    assert_eq!(screen.selected_cell(), Some((1, BORN)), "the next edit starts where this one was");
    let saved = database
        .value("SELECT concat_ws(' ', active, mood, next IS NULL, born IS NULL) FROM people WHERE id = 2");
    assert_eq!(saved.as_deref(), Some("f happy t t"));
}

impl Screen<'_> {
    /// In the calendar that is open.
    fn pick_day(&mut self, date: &str) {
        self.act(|window, cx| {
            let elements = snapshots(window);
            // A cell of the table can say the same.
            let calendar = ElementId::from("date-chooser");
            let mut days = elements.iter().filter(|element| element.path().contains(&calendar));
            let day = days.find(|element| element.label() == Some(date));
            let day = day.unwrap_or_else(|| {
                let same = elements.iter().filter(|element| element.label() == Some(date));
                panic!("{date} is not in the calendar, only {:?}", same.collect::<Vec<_>>())
            });
            let id = day.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }
}

/// `day` accepts NULL and has no time, `moment` has both a time and a value in every row.
fn choose_dates(screen: &mut Screen) {
    screen.open("visits");
    screen.wait_for("2 rows");
    const DAY: u64 = 1;
    const MOMENT: u64 = 2;
    // In the cell. The time stays when another day is picked, and can be changed beside the calendar.
    screen.double_click(cell(0, MOMENT));
    screen.pick_day("2020-02-15");
    assert!(!screen.has("date-null"), "this column needs a value");
    screen.click("date-time");
    screen.press("secondary-a");
    screen.input("23:59:58");
    screen.press("enter");
    screen.wait_for("2020-02-15 23:59:58");
    // In the form of the row, where the column accepts NULL.
    screen.click(cell(0, DAY));
    screen.toggle_row_form();
    screen.click(("row-value", DAY as usize));
    screen.click("date-null");
    screen.click(cell(1, DAY));
    screen.click(("row-value", DAY as usize));
    screen.pick_day("2020-02-20");
    assert!(!screen.has("date-chooser"));
    screen.toggle_row_form();
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 2 changes");
    // In a filter.
    screen.click("add-filter");
    screen.click(("filter-column", 0_usize));
    screen.pick("day");
    screen.click(("filter-value", 0_usize));
    screen.press("secondary-a");
    screen.input("2020-02-01");
    screen.pick_day("2020-02-20");
    screen.wait_for("1 row");
    assert!(screen.shows("2020-02-20") && !screen.shows("23:59:58"));
}

const VISITS: &str = "INSERT INTO visits VALUES
    (1, '2020-02-03', '2020-02-03 10:20:30'), (2, '2020-02-04', '2020-02-04 10:20:30')";

#[gpui_kit::test]
async fn picks_dates_in_a_file(cx: &mut TestAppContext) {
    let setup =
        format!("CREATE TABLE visits (id INTEGER PRIMARY KEY, day DATE, moment DATETIME NOT NULL); {VISITS}");
    let (file, url) = SqliteFile::create("dates", &setup);
    choose_dates(&mut open_database("swale-dates-file", "visits", url, cx));
    let days = "SELECT group_concat(coalesce(day, 'NULL'), ' ') FROM (SELECT * FROM visits ORDER BY id)";
    let days: String = file.open().query_row(days, [], |row| row.get(0)).unwrap();
    assert_eq!(days, "NULL 2020-02-20");
}

#[gpui_kit::test]
async fn picks_dates_on_postgres(cx: &mut TestAppContext) {
    let setup = format!(
        "CREATE TABLE visits (id int PRIMARY KEY, day date, moment timestamptz NOT NULL, local timestamp); {}",
        VISITS.replace("30')", "30', NULL)")
    );
    let Some((database, url)) = Database::create("swale_edit_dates", &setup) else { return };
    choose_dates(&mut open_database("swale-dates", "visits", url, cx));
    let saved = database.value("SELECT string_agg(coalesce(day::text, 'NULL'), ' ' ORDER BY id) FROM visits");
    assert_eq!(saved.as_deref(), Some("NULL 2020-02-20"));
}

/// Also for MariaDB.
#[gpui_kit::test]
async fn picks_dates_on_mysql(cx: &mut TestAppContext) {
    let Ok(server_url) = std::env::var("SWALE_TEST_MYSQL") else {
        eprintln!("skipped: SWALE_TEST_MYSQL is not set");
        return;
    };
    let mut url = url::Url::parse(&server_url).unwrap();
    url.set_path("swale_edit_dates");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let run = async |url: &str, statement: &str| {
            let server = Arc::new(Server::connect(url, None).await.unwrap());
            let approval = Approval::for_test(&server, &[statement.to_owned()], None);
            server.run_and_change(approval, 10).await.unwrap();
        };
        run(&server_url, "DROP DATABASE IF EXISTS swale_edit_dates").await;
        run(&server_url, "CREATE DATABASE swale_edit_dates").await;
        run(url.as_str(), "CREATE TABLE visits (id int PRIMARY KEY, day date, moment datetime NOT NULL)")
            .await;
        run(url.as_str(), VISITS).await;
    });
    choose_dates(&mut open_database("swale-dates-mysql", "visits", url.into(), cx));
}

#[gpui_kit::test]
async fn the_filter_suggests_what_can_be_typed(cx: &mut TestAppContext) {
    let (_file, url) = SqliteFile::create("suggesting", PEOPLE);
    let mut screen = open_database("swale-suggesting", "people", url, cx);
    screen.open("people");
    screen.wait_for("4 rows");
    screen.click("filter");
    // One key at a time, as a person types.
    for key in ["c", "i", "tab", "space", "=", "space", "'", "o", "s", "l", "o", "'"] {
        screen.press(key);
    }
    // The list is closed, so Enter runs the filter. The table writes Oslo.
    screen.press("enter");
    screen.wait_for("No rows with 'oslo'. ");
    screen.click("use-spelling");
    screen.wait_for("Oslo");
    assert!(!screen.has("use-spelling"));
    screen.press("secondary-f");
    screen.press("secondary-a");
    screen.input("city = 'oslo'");
    screen.press("enter");
    screen.wait_for("No rows with 'oslo'. ");
    screen.click("ignore-case");
    screen.wait_for("Oslo");

    // AND is offered after a space, and Enter runs the filter all the same.
    screen.press("secondary-f");
    screen.press("secondary-a");
    screen.input("id = 2");
    screen.press("space");
    screen.wait_for("OR");
    screen.press("enter");
    screen.wait_for("Rome");
    assert!(!screen.shows("id = 2 AND"));
    // Unless it was chosen: down to OR.
    screen.press("space");
    screen.press("down");
    screen.press("enter");
    screen.input(" id = 4");
    screen.press("enter");
    screen.wait_for("2 rows");
}

#[gpui_kit::test]
async fn a_name_in_the_wrong_case_can_be_put_right(cx: &mut TestAppContext) {
    const SETUP: &str = "
        CREATE TYPE state AS ENUM ('new', 'paid');
        CREATE TABLE people (id int PRIMARY KEY, \"createdAt\" text NOT NULL, state state);
        INSERT INTO people VALUES (1, 'May', 'new'), (2, 'June', 'paid')";
    let Some((_database, url)) = Database::create("swale_edit_window_case", SETUP) else { return };
    let mut screen = open_database("swale-case", "people", url, cx);
    screen.open("people");
    screen.wait_for("2 rows");
    screen.click("filter");
    screen.input("createdat = 'June'");
    screen.press("enter");
    screen.wait_for("Use \"createdAt\"");
    screen.click("use-right-case");
    screen.wait_for("1 row");
}

#[gpui_kit::test]
async fn one_edit_changes_every_selected_row(cx: &mut TestAppContext) {
    let (file, url) = SqliteFile::create("blocks", PEOPLE);
    let mut screen = open_database("swale-blocks", "people", url, cx);
    screen.open("people");
    screen.wait_for("4 rows");
    const ID: u64 = 0;
    const CITY: u64 = 1;
    const NOTE: u64 = 2;
    let extending = ClickOptions::new().with_modifiers(Modifiers::shift());

    // Three rows, typed once, on the cell that was clicked last.
    screen.click(cell(0, CITY));
    screen.act(|window, cx| window.click_with_options(cell(2, CITY), extending, cx));
    screen.input("Bonn");
    screen.wait_for("3 rows");
    screen.press("enter");
    screen.wait_for("3 changes, not saved");
    screen.press("secondary-z");
    assert!(!screen.has_changes(), "one step takes all of it back");
    screen.press("secondary-shift-z");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 3 changes");

    // A block of cells with the keys. The key of a row cannot change, so its cells stay as they are.
    assert!(screen.has("undo-saved"));
    screen.click(cell(2, ID));
    screen.press("backspace");
    assert!(!screen.has("undo-saved"), "the button to undo is beside another notice");
    screen.press("shift-right");
    screen.press("shift-right");
    screen.press("shift-down");
    screen.press("backspace");
    screen.wait_for("2 cells were left out.");
    screen.wait_for("2 changes, not saved");
    screen.press("secondary-z");

    // A copied block fills one of the same size, and one value fills all of it.
    screen.click(cell(2, CITY));
    screen.press("shift-right");
    screen.press("shift-down");
    screen.act(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("Rom\tx\nPisa\ty\n".into())));
    screen.press("secondary-v");
    screen.wait_for("Pisa");
    screen.act(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("a\nb\nc\n".into())));
    screen.press("secondary-v");
    screen.wait_for("Nothing was pasted.");

    // With the mouse, from one cell to another.
    let middle = |screen: &mut Screen, id: ElementId| {
        let mut middle = point(px(0.), px(0.));
        screen.act(|window, _| middle = window.find(id).bounds().center());
        middle
    };
    let (from, to) = (middle(&mut screen, cell(0, NOTE)), middle(&mut screen, cell(1, NOTE)));
    screen.act(|window, cx| {
        let moved = |position, pressed_button| {
            PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button, ..Default::default() })
        };
        window.dispatch_event(moved(from, None), cx);
        let down = MouseDownEvent {
            button: MouseButton::Left,
            position: from,
            click_count: 1,
            ..Default::default()
        };
        window.dispatch_event(PlatformInput::MouseDown(down), cx);
        window.dispatch_event(moved(to, Some(MouseButton::Left)), cx);
        let up =
            MouseUpEvent { button: MouseButton::Left, position: to, click_count: 1, ..Default::default() };
        window.dispatch_event(PlatformInput::MouseUp(up), cx);
    });
    screen.input("new");
    screen.wait_for("2 rows");
    screen.press("enter");
    screen.press("secondary-s");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Saved 4 changes");
    let rows = || {
        let rows = "SELECT group_concat(city || ' ' || coalesce(note, '-'))
                    FROM (SELECT * FROM people ORDER BY id)";
        file.open().query_row(rows, [], |row| row.get::<_, String>(0)).unwrap()
    };
    assert_eq!(rows(), "Bonn new,Bonn new,Rom x,Pisa y");
    // The old rows of all of them were kept.
    screen.click("undo-saved");
    screen.wait_for("Run change");
    screen.click("confirm-change");
    screen.wait_for("Undid 1 change");
    assert_eq!(rows(), "Bonn a,Bonn -,Bonn -,Oslo b");
}
