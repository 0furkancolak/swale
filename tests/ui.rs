//! Drives the real window without showing it: `cargo test --features driver`
#![cfg(feature = "driver")]

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ElementId, Entity, Role, TestAppContext, Window, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    connections::{Connection, ConnectionStore, Environment},
    db::PAGE_ROWS,
    discovery::{self, Found},
    products::PRODUCTS,
    secrets,
    view::Workspace,
};
use tokio_postgres::NoTls;

/// The work happens on tokio's threads, which the test's clock does not control.
fn wait_until(cx: &mut TestAppContext, what: &str, mut is_done: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if is_done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open_window(store: ConnectionStore, cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Workspace>) {
    cx.executor().allow_parking();
    discovery::always_find(vec![
        local_server("shop-postgres-1", 1, false),
        local_server("PostgreSQL", 5432, true),
    ]);
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    let mut content = None;
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        content = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    (window, content.unwrap())
}

/// Nothing listens on port 1, and a tunnel is never tried.
fn local_server(name: &str, port: u16, is_tunnel: bool) -> Found {
    Found {
        name: name.to_owned(),
        product: &PRODUCTS[0],
        is_guess: is_tunnel,
        version: None,
        port,
        project: (!is_tunnel).then(|| "shop".to_owned()),
        is_tunnel,
        container: None,
    }
}

fn in_window(
    window: WindowHandle<Root>,
    cx: &mut TestAppContext,
    action: impl FnOnce(&mut Window, &mut App),
) {
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        action(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn is_on_screen(window: WindowHandle<Root>, id: impl Into<ElementId>, cx: &mut TestAppContext) -> bool {
    let mut is_found = false;
    in_window(window, cx, |window, _| is_found = window.try_find(id).is_some());
    is_found
}

/// Where a row of the tree is, or None while it is not on screen.
fn tree_row(window: WindowHandle<Root>, label: &str, cx: &mut TestAppContext) -> Option<usize> {
    let mut found = None;
    in_window(window, cx, |window, _| {
        let rows = window.find_all_by_role(Role::TreeItem);
        let row = rows.iter().find(|row| row.label() == Some(label));
        if let Some(ElementId::Integer(index)) = row.and_then(|row| row.path().last()) {
            found = Some(*index as usize);
        }
    });
    found
}

fn click_tree_row(window: WindowHandle<Root>, label: &str, cx: &mut TestAppContext) {
    wait_until(cx, label, |cx| tree_row(window, label, cx).is_some());
    let index = tree_row(window, label, cx).unwrap();
    in_window(window, cx, |window, cx| window.click(("tree-row", index), cx));
}

/// Opens one of the menus and chooses in it.
fn choose(window: WindowHandle<Root>, menu: &'static str, label: &'static str, cx: &mut TestAppContext) {
    in_window(window, cx, |window, cx| window.click(menu, cx));
    in_window(window, cx, |window, cx| {
        let items = window.find_all_by_role(Role::MenuItem);
        let item = items.iter().find(|item| item.label() == Some(label)).expect(label);
        let id = item.path().last().unwrap().clone();
        window.within("popup-menu").click(id, cx);
    });
}

fn loaded_rows(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<usize> {
    workspace.read_with(cx, |workspace, cx| workspace.browser()?.read(cx).loaded_rows(cx))
}

fn current_database(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> String {
    workspace.read_with(cx, |workspace, cx| {
        let browser = workspace.browser().expect("a connection is open");
        browser.read(cx).current_database().to_owned()
    })
}

fn temporary_store(name: &str) -> (ConnectionStore, PathBuf) {
    let folder = std::env::temp_dir().join(format!("swale-{name}-{}", std::process::id()));
    (ConnectionStore::in_folder(folder.clone()), folder)
}

fn save_connection(store: &ConnectionStore, url: &str) {
    // The test never touches the keychain of whoever runs it.
    secrets::keep_in_memory();
    let (url, credentials) = secrets::split_url(url).unwrap();
    let connection = Connection::new("Test".into(), url);
    secrets::save(&connection, &credentials).unwrap();
    store.save(&[connection]).unwrap();
}

#[gpui_kit::test]
async fn enter_keeps_the_form_open_and_shows_why_connecting_failed(cx: &mut TestAppContext) {
    let (store, folder) = temporary_store("refused");
    let (window, _) = open_window(store, cx);
    in_window(window, cx, |window, cx| window.click("add-connection", cx));
    in_window(window, cx, |window, cx| {
        window.click("url", cx);
        // Nothing listens on port 1.
        window.input("postgres://me:secret@127.0.0.1:1/shop", cx);
    });
    in_window(window, cx, |window, cx| window.press("enter", cx));
    wait_until(cx, "the error in the form", |cx| is_on_screen(window, "connect-error", cx));
    assert!(!folder.exists(), "a connection that never worked was saved");
}

#[gpui_kit::test]
async fn asks_before_a_password_travels_without_tls(cx: &mut TestAppContext) {
    // The test never touches the keychain of whoever runs it.
    secrets::keep_in_memory();
    let (store, folder) = temporary_store("exposed");
    let (window, _) = open_window(store, cx);
    in_window(window, cx, |window, cx| window.click("add-connection", cx));
    in_window(window, cx, |window, cx| {
        window.click("url", cx);
        window.input("DATABASE_URL='postgresql+asyncpg://me:secret@db.invalid/shop?pgbouncer=true'", cx);
    });
    in_window(window, cx, |window, cx| window.press("enter", cx));
    wait_until(cx, "the question", |cx| is_on_screen(window, "require-tls", cx));
    in_window(window, cx, |window, cx| window.click("require-tls", cx));
    assert!(!is_on_screen(window, "require-tls", cx));
    assert!(!is_on_screen(window, "connect-error", cx) && !folder.exists());

    in_window(window, cx, |window, cx| window.click("details", cx));
    let is_shown = |id: ElementId, cx: &mut TestAppContext| is_on_screen(window, id, cx);
    assert!(is_shown("host".into(), cx) && is_shown(("parameter-name", 0_usize).into(), cx));
    // The details stand in for the URL, and it comes back.
    assert!(!is_shown("url".into(), cx));
    in_window(window, cx, |window, cx| window.click("details", cx));
    assert!(is_shown("url".into(), cx) && !is_shown("host".into(), cx));
}

#[gpui_kit::test]
async fn a_pasted_path_opens_a_sqlite_file(cx: &mut TestAppContext) {
    let (store, folder) = temporary_store("file");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("my shop.db");
    let created = rusqlite::Connection::open(&file).unwrap();
    created
        .execute_batch("CREATE TABLE orders (id INTEGER PRIMARY KEY); INSERT INTO orders VALUES (7)")
        .unwrap();
    drop(created);

    let (window, workspace) = open_window(store, cx);
    in_window(window, cx, |window, cx| window.click("add-connection", cx));
    in_window(window, cx, |window, cx| {
        window.click("url", cx);
        window.input(file.to_str().unwrap(), cx);
    });
    in_window(window, cx, |window, cx| window.click("test", cx));
    wait_until(cx, "the answer of the test", |cx| is_on_screen(window, "test-answer", cx));
    assert!(!folder.join("connections.json").exists(), "a test saved the connection");
    in_window(window, cx, |window, cx| window.press("enter", cx));
    wait_until(cx, "the table in the tree", |cx| is_on_screen(window, ("tree-row", 0_usize), cx));
    in_window(window, cx, |window, cx| window.click(("tree-row", 0_usize), cx));
    wait_until(cx, "the only row", |cx| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.browser().is_some_and(|browser| browser.read(cx).loaded_rows(cx) == Some(1))
        })
    });
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn opens_a_saved_connection_and_a_table(cx: &mut TestAppContext) {
    let Ok(server_url) = std::env::var("SWALE_TEST_POSTGRES") else {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
        return;
    };
    let mut url = url::Url::parse(&server_url).unwrap();
    url.set_path("swale_ui_test");
    let url = String::from(url);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        run_sql(&server_url, "DROP DATABASE IF EXISTS swale_ui_test WITH (FORCE)").await;
        run_sql(&server_url, "CREATE DATABASE swale_ui_test").await;
        run_sql(&url, "CREATE TABLE numbers AS SELECT generate_series(1, 1000) AS id").await;
    });

    let (store, folder) = temporary_store("browse");
    save_connection(&store, &url);
    let (window, workspace) = open_window(store, cx);
    click_tree_row(window, "numbers", cx);
    wait_until(cx, "the first page", |cx| loaded_rows(&workspace, cx) == Some(PAGE_ROWS));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn opens_a_second_database_and_the_structure_of_a_table(cx: &mut TestAppContext) {
    let Ok(server_url) = std::env::var("SWALE_TEST_POSTGRES") else {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
        return;
    };
    let url_of = |database: &str| {
        let mut url = url::Url::parse(&server_url).unwrap();
        url.set_path(database);
        String::from(url)
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        for (database, table) in [("swale_ui_first", "apples"), ("swale_ui_second", "pears")] {
            create_database(&server_url, database).await;
            let reset = format!("DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id int PRIMARY KEY)");
            run_sql(&url_of(database), &reset).await;
        }
        run_sql(&url_of("swale_ui_second"), "INSERT INTO pears VALUES (1), (2), (3)").await;
    });

    let (store, folder) = temporary_store("databases");
    save_connection(&store, &url_of("swale_ui_first"));
    let (window, workspace) = open_window(store, cx);
    wait_until(cx, "the only table, which opens by itself", |cx| loaded_rows(&workspace, cx) == Some(0));
    assert_eq!(tree_row(window, "pears", cx), None, "a closed database was read");

    click_tree_row(window, "swale_ui_second", cx);
    click_tree_row(window, "pears", cx);
    wait_until(cx, "the rows of the second database", |cx| loaded_rows(&workspace, cx) == Some(3));
    assert_eq!(current_database(&workspace, cx), "swale_ui_second");
    assert!(tree_row(window, "apples", cx).is_some(), "the first database closed in the tree");

    in_window(window, cx, |window, cx| window.click("show-structure", cx));
    wait_until(cx, "the structure", |cx| is_on_screen(window, "copy-ddl", cx));

    // The quick search opens a table by its name, whatever is on screen.
    in_window(window, cx, |window, cx| window.press("secondary-k", cx));
    in_window(window, cx, |window, cx| window.input("app", cx));
    in_window(window, cx, |window, cx| window.press("enter", cx));
    wait_until(cx, "the found table", |cx| current_database(&workspace, cx) == "swale_ui_first");
    // Only the other table was left on its structure.
    wait_until(cx, "its rows", |cx| loaded_rows(&workspace, cx) == Some(0));
    click_tree_row(window, "pears", cx);
    in_window(window, cx, |window, cx| window.click("show-data", cx));
    wait_until(cx, "every row", |cx| loaded_rows(&workspace, cx) == Some(3));

    // It also looks for a text in the rows of the open table.
    in_window(window, cx, |window, cx| window.press("secondary-k", cx));
    in_window(window, cx, |window, cx| window.input("2", cx));
    in_window(window, cx, |window, cx| window.press("enter", cx));
    wait_until(cx, "the row with the text", |cx| loaded_rows(&workspace, cx) == Some(1));

    // Queries go to the database of the row chosen last.
    choose(window, "pages", "New query", cx);
    assert_eq!(current_database(&workspace, cx), "swale_ui_second");
    click_tree_row(window, "apples", cx);
    wait_until(cx, "the first database again", |cx| current_database(&workspace, cx) == "swale_ui_first");

    // A broken connection opens again when its next table is chosen.
    let break_connections = || {
        runtime.block_on(async {
            let end =
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = 'swale_ui_second'";
            run_sql(&server_url, end).await;
        });
    };
    break_connections();
    std::thread::sleep(Duration::from_millis(200));
    click_tree_row(window, "pears", cx);
    // With the filter it had.
    wait_until(cx, "the rows after connecting again", |cx| loaded_rows(&workspace, cx) == Some(1));

    // So does one that breaks under an open table.
    break_connections();
    in_window(window, cx, |window, cx| window.press("secondary-r", cx));
    wait_until(cx, "the error under the rows", |cx| is_on_screen(window, "retry", cx));
    in_window(window, cx, |window, cx| window.click("retry", cx));
    wait_until(cx, "the rows after trying again", |cx| {
        loaded_rows(&workspace, cx) == Some(1) && !is_on_screen(window, "retry", cx)
    });
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn the_keyboard_reaches_the_tree_and_the_page(cx: &mut TestAppContext) {
    let (store, folder) = temporary_store("keys");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("shop.db");
    let created = rusqlite::Connection::open(&file).unwrap();
    created
        .execute_batch("CREATE TABLE apples (id); CREATE TABLE pears (id); INSERT INTO pears VALUES (7)")
        .unwrap();
    drop(created);
    let url = url::Url::from_file_path(&file).unwrap().as_str().replacen("file", "sqlite", 1);
    save_connection(&store, &url);

    let (window, workspace) = open_window(store, cx);
    let press = |key: &'static str, cx: &mut TestAppContext| {
        in_window(window, cx, |window, cx| window.press(key, cx));
    };
    // Nothing has the focus yet.
    press("secondary-shift-n", cx);
    assert!(is_on_screen(window, "url", cx));
    press("escape", cx);
    wait_until(cx, "the tables", |cx| tree_row(window, "pears", cx).is_some());

    assert!(is_on_screen(window, "overview", cx));
    press("secondary-shift-e", cx);
    press("p", cx);
    press("e", cx);
    assert_eq!(tree_row(window, "apples", cx), None, "typing did not narrow the tree");
    press("backspace", cx);
    assert_eq!(loaded_rows(&workspace, cx), None, "moving to a table opened it");
    press("enter", cx);
    wait_until(cx, "the row of the chosen table", |cx| loaded_rows(&workspace, cx) == Some(1));

    // Another arrow shows the columns, and opens nothing.
    press("escape", cx);
    press("right", cx);
    wait_until(cx, "the column", |cx| tree_row(window, "id", cx).is_some());
    press("left", cx);
    assert_eq!(tree_row(window, "id", cx), None);

    // A click opens a row that the arrows only moved to.
    press("up", cx);
    assert_eq!(loaded_rows(&workspace, cx), Some(1));
    click_tree_row(window, "apples", cx);
    wait_until(cx, "the empty table", |cx| loaded_rows(&workspace, cx) == Some(0));

    press("secondary-b", cx);
    assert_eq!(tree_row(window, "pears", cx), None);
    press("f6", cx);
    assert!(tree_row(window, "pears", cx).is_some());
    press("secondary-shift-h", cx);
    assert!(is_on_screen(window, "examine-again", cx));
    press("secondary-shift-o", cx);
    assert!(is_on_screen(window, "overview", cx));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn an_unsaved_change_is_not_lost_without_asking(cx: &mut TestAppContext) {
    let Ok(server_url) = std::env::var("SWALE_TEST_POSTGRES") else {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
        return;
    };
    let mut url = url::Url::parse(&server_url).unwrap();
    url.set_path("swale_ui_unsaved");
    let url = String::from(url);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        create_database(&server_url, "swale_ui_unsaved").await;
        let reset = "DROP TABLE IF EXISTS apples, pears;
            CREATE TABLE apples (id int PRIMARY KEY, name text); INSERT INTO apples VALUES (1, 'red');
            CREATE TABLE pears (id int PRIMARY KEY)";
        run_sql(&url, reset).await;
    });
    let (store, folder) = temporary_store("unsaved");
    save_connection(&store, &url);
    let (window, workspace) = open_window(store, cx);
    let change_a_name = |cx: &mut TestAppContext| {
        click_tree_row(window, "apples", cx);
        wait_until(cx, "the row", |cx| loaded_rows(&workspace, cx) == Some(1));
        in_window(window, cx, |window, cx| window.double_click(("table-cell", 1_u64), cx));
        in_window(window, cx, |window, cx| window.input("green", cx));
        in_window(window, cx, |window, cx| window.press("enter", cx));
        assert!(is_on_screen(window, "discard-changes", cx), "nothing was changed");
    };
    change_a_name(cx);

    // Another table is another tab, so nothing is lost and nothing is asked.
    click_tree_row(window, "pears", cx);
    wait_until(cx, "the other table", |cx| loaded_rows(&workspace, cx) == Some(0));
    click_tree_row(window, "apples", cx);
    assert!(is_on_screen(window, "discard-changes", cx), "looking at another tab lost the change");

    in_window(window, cx, |window, cx| window.press("secondary-w", cx));
    assert!(is_on_screen(window, "ok", cx), "the tab closed without asking");
    in_window(window, cx, |window, cx| window.click("cancel", cx));
    assert!(is_on_screen(window, "discard-changes", cx), "staying lost the change");
    choose(window, "connection-menu", "Close", cx);
    assert!(!is_on_screen(window, "add-connection", cx), "the connection closed without asking");
    in_window(window, cx, |window, cx| window.click("ok", cx));
    assert!(is_on_screen(window, "add-connection", cx));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

/// Keeps one from an earlier run, because dropping a database makes the server write everything to disk first.
async fn create_database(server_url: &str, name: &str) {
    let (client, connection) = tokio_postgres::connect(server_url, NoTls).await.unwrap();
    tokio::spawn(connection);
    if client.query_opt("SELECT FROM pg_database WHERE datname = $1", &[&name]).await.unwrap().is_none() {
        client.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
    }
}

async fn run_sql(url: &str, sql: &str) {
    let (client, connection) = tokio_postgres::connect(url, NoTls).await.unwrap();
    tokio::spawn(connection);
    client.batch_execute(sql).await.unwrap();
}

#[gpui_kit::test]
async fn a_silent_database_on_this_mac_fills_the_form_and_a_tunnel_stays_unmarked(cx: &mut TestAppContext) {
    // The test never touches the keychain of whoever runs it.
    secrets::keep_in_memory();
    let (store, folder) = temporary_store("local");
    let saved = || ConnectionStore::in_folder(folder.clone()).load().unwrap();
    let (window, _) = open_window(store, cx);
    for (index, environment) in [Some(Environment::Development), None].into_iter().enumerate() {
        wait_until(cx, "the list on the first page", |cx| {
            is_on_screen(window, ("local-database", index), cx)
        });
        in_window(window, cx, |window, cx| window.click(("local-database", index), cx));
        wait_until(cx, "the form", |cx| is_on_screen(window, "save", cx));
        in_window(window, cx, |window, _| {
            assert_eq!(window.find("password").focused(), Some(true), "the cursor is somewhere else");
            // Nobody is logged in through a tunnel by itself, so there is nothing to explain.
            let reason = window.try_find("connect-error").map(|reason| format!("{reason:?}"));
            let expected = (index == 0).then_some("Nothing answers at localhost:1.");
            assert_eq!(reason.is_some(), expected.is_some());
            assert!(reason.unwrap_or_default().contains(expected.unwrap_or_default()));
        });
        in_window(window, cx, |window, cx| window.click("save", cx));
        wait_until(cx, "the saved connection", |_| saved().len() == index + 1);
        // Loading the list again must not mark the tunnel either.
        assert_eq!(saved()[index].environment, environment);
    }
    assert_eq!(saved()[0].name, "shop-postgres-1");
    assert_eq!(saved()[0].url, "postgres://postgres@localhost:1");
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn the_form_says_that_a_server_needs_no_database(cx: &mut TestAppContext) {
    let (store, _) = temporary_store("optional");
    let (window, _) = open_window(store, cx);
    let shown = |url: &'static str, cx: &mut TestAppContext| {
        in_window(window, cx, |window, cx| window.press("secondary-shift-n", cx));
        in_window(window, cx, |window, cx| {
            window.click("url", cx);
            window.input(url, cx);
        });
        in_window(window, cx, |window, cx| window.click("details", cx));
        let mut field = None;
        in_window(window, cx, |window, _| {
            field = window.try_find("database").map(|field| format!("{field:?}"));
        });
        in_window(window, cx, |window, cx| window.press("escape", cx));
        field
    };
    for url in ["postgres://localhost", "mysql://localhost", "mongodb://localhost", "sqlserver://localhost"] {
        let field = shown(url, cx).expect(url);
        assert!(field.contains("Optional"), "{field}");
    }
    assert_eq!(shown("sqlite:///tmp/shop.db", cx), None, "a file has no other databases");
}
