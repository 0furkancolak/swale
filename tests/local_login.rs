//! Logs in to the containers of `scripts/local-databases.sh`, as a click in the list does. CI starts them on Linux.
#![cfg(feature = "driver")]

use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, ElementId, Role, TestAppContext,
    base::Root,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    connection_url,
    connections::{Connection, ConnectionStore},
    discovery::{
        self, Found,
        login::{self, NotLoggedIn},
    },
    secrets,
    view::Workspace,
};

/// Cassandra and SQL Server need a while to start.
const START_TIMEOUT: Duration = Duration::from_secs(240);
const NAME_START: &str = "swale-login-";

struct Expected {
    name: &'static str,
    user: &'static str,
    /// Lets nobody in without a password.
    needs_password: bool,
}

const EXPECTED: [Expected; 12] = [
    Expected { name: "postgres", user: "shop", needs_password: true },
    Expected { name: "cockroach", user: "root", needs_password: false },
    Expected { name: "mysql", user: "shop", needs_password: true },
    Expected { name: "mariadb", user: "root", needs_password: true },
    Expected { name: "redis", user: "", needs_password: true },
    Expected { name: "valkey", user: "", needs_password: true },
    Expected { name: "mongo", user: "shop", needs_password: true },
    Expected { name: "clickhouse", user: "shop", needs_password: true },
    Expected { name: "sqlserver", user: "sa", needs_password: true },
    Expected { name: "cassandra", user: "cassandra", needs_password: false },
    Expected { name: "elasticsearch", user: "elastic", needs_password: true },
    Expected { name: "qdrant", user: "", needs_password: true },
];

async fn find(name: &str) -> Found {
    let name = format!("{NAME_START}{name}");
    let found = discovery::find().await.into_iter().find(|found| found.name == name);
    found.unwrap_or_else(|| panic!("{name} is not in the list"))
}

/// Tries again while the server starts.
async fn log_in(found: &Found) -> Connection {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match login::log_in(found.clone()).await {
            Ok(connection) => return connection,
            Err(error) => assert!(Instant::now() < deadline, "{}: {error:#}", found.name),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test]
#[ignore = "needs the containers of scripts/local-databases.sh"]
async fn a_click_logs_in_to_every_kind_of_database() {
    // The test never touches the keychain of whoever runs it.
    secrets::keep_in_memory();
    for expected in EXPECTED {
        let found = find(expected.name).await;
        let connection = log_in(&found).await;
        let url = connection_url::parse(&connection.url).unwrap().url;
        assert_eq!((connection.name.as_str(), url.user.as_str()), (found.name.as_str(), expected.user));
        assert!(!secrets::is_in_url(&connection.url), "{}", connection.url);
        assert_eq!(secrets::load(&connection).unwrap().password.is_some(), expected.needs_password);

        // Any engine opens without the name of a database, and lists those it has.
        let without_database = connection_url::ConnectionUrl { database: String::new(), ..url };
        let connection = Connection { url: without_database.to_url().unwrap(), ..connection };
        let server = connection.open("").await.unwrap_or_else(|error| panic!("{}: {error:#}", found.name));
        let databases = server.databases().await.unwrap();
        let current = server.current_database().await.unwrap();
        server.relations().await.unwrap();
        println!("{}: {current:?} of {databases:?}", found.name);
        if expected.name == "postgres" {
            // There is no database named after the user.
            assert_eq!(current, "postgres");
        }
        if ["postgres", "mysql"].contains(&expected.name) {
            assert!(databases.contains(&"orders".to_owned()));
        }

        // What the server says to a login that is not enough counts as such.
        if expected.needs_password {
            let stranger = Found { container: None, ..found };
            let error = login::log_in(stranger).await.expect_err(expected.name);
            println!("{}: {error:#}", expected.name);
            assert!(matches!(error.downcast_ref(), Some(NotLoggedIn::NeedsPassword { .. })), "{error:#}");
        }
    }
}

#[tokio::test]
#[ignore = "needs the containers of scripts/local-databases.sh"]
async fn a_password_in_a_file_of_the_container_is_asked_for() {
    secrets::keep_in_memory();
    let found = find("secret").await;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        let error = login::log_in(found.clone()).await.expect_err("nobody gave the password");
        if matches!(error.downcast_ref(), Some(NotLoggedIn::NeedsPassword { .. })) {
            return;
        }
        assert!(Instant::now() < deadline, "{error:#}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[gpui_kit::test]
#[ignore = "needs the containers of scripts/local-databases.sh"]
async fn a_click_in_the_list_opens_the_database_and_saves_it(cx: &mut TestAppContext) {
    secrets::keep_in_memory();
    let started = tokio::runtime::Runtime::new().unwrap();
    started.block_on(async { log_in(&find("postgres").await).await });

    let folder = std::env::temp_dir().join(format!("swale-local-login-{}", std::process::id()));
    let store = ConnectionStore::in_folder(folder.clone());
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    let mut content = None;
    let window = cx.open_window(size(px(1200.), px(1600.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        content = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = content.unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut is_clicked = false;
    loop {
        cx.run_until_parked();
        let is_open = workspace.read_with(cx, |workspace, _| workspace.browser().is_some());
        if is_open {
            break;
        }
        assert!(Instant::now() < deadline, "the database did not open, clicked: {is_clicked}");
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            let rows = window.find_all_by_role(Role::Button);
            let label = format!("Open {NAME_START}postgres,");
            let row = rows.iter().find(|row| row.label().is_some_and(|shown| shown.starts_with(&label)));
            let id: Option<ElementId> = row.and_then(|row| row.path().last()).cloned();
            if let Some(id) = id.filter(|_| !is_clicked) {
                is_clicked = true;
                window.click(id, cx);
            }
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let saved = ConnectionStore::in_folder(folder.clone()).load().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].name, format!("{NAME_START}postgres"));
    std::fs::remove_dir_all(folder).unwrap();
}
