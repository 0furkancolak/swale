//! The page in a real window, against the PostgreSQL server in `SWALE_TEST_POSTGRES`:
//! `cargo test --features driver --test activity_window`
#![cfg(feature = "driver")]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ElementId, TestAppContext, Window, WindowHandle, base::Root, px, size,
    test::TestWindowExt as _,
};
use swale::{
    connections::{Connection, Environment},
    db::Server,
    guard::Place,
    view::{ActivityView, approval},
};
use tokio_postgres::NoTls;

const SESSION_COLUMN: u64 = 0;

/// How the kit names a cell.
fn cell(row: u64, column: u64) -> ElementId {
    ("table-cell", (row << 32) | column).into()
}

struct Screen<'a> {
    window: WindowHandle<Root>,
    cx: &'a mut TestAppContext,
}

impl Screen<'_> {
    fn act<T>(&mut self, action: impl FnOnce(&mut Window, &mut App) -> T) -> T {
        let result = self.cx.update_window(self.window.into(), |_, window, cx| {
            window.render_frame(cx);
            action(window, cx)
        });
        self.cx.run_until_parked();
        result.unwrap()
    }

    fn shows(&mut self, id: impl Into<ElementId>) -> bool {
        self.act(|window, _| window.try_find(id).is_some())
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        self.act(|window, cx| window.click(id, cx));
    }

    /// The work happens on tokio's threads, which the test's clock does not control.
    fn wait_until(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !is_done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.cx.executor().advance_clock(Duration::from_millis(100));
        }
    }
}

#[gpui_kit::test]
async fn a_session_ends_only_after_the_review(cx: &mut TestAppContext) {
    let Ok(url) = std::env::var("SWALE_TEST_POSTGRES") else { return };
    let folder = std::env::temp_dir().join(format!("swale-activity-window-{}", std::process::id()));
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    cx.executor().allow_parking();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (server, other) = runtime.block_on(async {
        let server = Arc::new(Server::connect(&url, None).await.unwrap());
        let (client, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
        tokio::spawn(connection);
        client.simple_query("select 'a secret value'").await.unwrap();
        (server, client)
    });
    cx.update(|cx| {
        cx.set_global(swale::runtime::build().unwrap());
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        let connection = Connection {
            environment: Some(Environment::Development),
            ..Connection::new("Shop".into(), String::new())
        };
        approval::opened(&server, Place::new(connection, "postgres".into()), cx);
    });
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let view = cx.new(|cx| ActivityView::new(server, window, cx));
        Root::new(view, window, cx)
    });
    let mut screen = Screen { window, cx };

    screen.wait_until("the session", |screen| screen.shows(cell(0, SESSION_COLUMN)));
    assert!(!screen.shows(cell(1, SESSION_COLUMN)), "Swale lists itself, or the server has other clients");
    screen.click(cell(0, SESSION_COLUMN));
    screen.click("end-session");
    screen.click("accept-loss");
    screen.click("confirm-change");
    assert!(screen.shows("confirm-change"), "the name of the database was not asked for");
    screen.click("cancel-change");
    assert!(
        runtime.block_on(other.simple_query("select 'a secret value'")).is_ok(),
        "it ended without a yes"
    );

    // The selection is still there after the list was loaded again.
    screen.click("end-session");
    screen.click("accept-loss");
    screen.act(|window, cx| {
        window.click("destroyed-name", cx);
        window.input("postgres", cx);
    });
    screen.click("confirm-change");
    screen.wait_until("the end of the session", |_| other.is_closed());
    screen.wait_until("the list", |screen| !screen.shows(cell(0, SESSION_COLUMN)));

    let log = std::fs::read_to_string(folder.join("changes.jsonl")).unwrap();
    assert!(log.contains("pg_terminate_backend") && !log.contains("secret"), "{log}");
    std::fs::remove_dir_all(folder).unwrap();
}
