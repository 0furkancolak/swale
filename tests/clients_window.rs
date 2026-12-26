//! What an MCP client proposed runs only after the review: `cargo test --features driver --test clients_window`
#![cfg(feature = "driver")]

use std::{fs, time::Duration};

use gpui_kit::{
    AppContext as _, TestAppContext, Window, WindowHandle, base::Root, px, size, test::TestWindowExt as _,
};
use swale::{
    connections::{Connection, Environment},
    mcp::proposals::{self, Proposal},
    view::ClientsView,
};

fn in_window<T>(
    window: WindowHandle<Root>,
    cx: &mut TestAppContext,
    action: impl FnOnce(&mut Window, &mut gpui_kit::App) -> T,
) -> T {
    let result = cx
        .update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            action(window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    result
}

#[gpui_kit::test]
async fn a_proposal_waits_for_the_review(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = std::env::temp_dir().join(format!("swale-clients-window-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    let file = folder.join("shop.db");
    rusqlite::Connection::open(&file).unwrap().execute_batch("create table orders (id integer)").unwrap();
    let connection = Connection {
        environment: Some(Environment::Development),
        ..Connection::new(
            "Shop".into(),
            swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(),
        )
    };
    let waiting = proposals::folder().unwrap();
    let statement = "insert into orders values (1)".to_owned();
    let proposal =
        Proposal::new(connection.id.clone(), String::new(), statement, "A test".into(), "Codex".into());
    proposals::add(&waiting, &proposal).unwrap();

    cx.update(|cx| {
        cx.set_global(swale::runtime::build().unwrap());
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
    });
    let window = cx.open_window(size(px(1000.), px(900.)), |window, cx| {
        let view = cx.new(|cx| ClientsView::new(vec![connection], cx));
        Root::new(view, window, cx)
    });
    in_window(window, cx, |window, cx| window.click(("review-proposal", 0_usize), cx));
    let mut is_asked = false;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(20));
        cx.run_until_parked();
        is_asked = in_window(window, cx, |window, _| window.try_find("accept-loss").is_some());
        if is_asked {
            break;
        }
    }
    assert!(is_asked, "the review did not open");
    in_window(window, cx, |window, cx| window.click("accept-loss", cx));
    assert!(in_window(window, cx, |window, _| window.try_find("confirm-change").is_some()));
    in_window(window, cx, |window, cx| window.press("enter", cx));

    // Enter cancelled it: the proposal still waits, and nothing changed.
    assert_eq!(proposals::list(&waiting).unwrap().len(), 1);
    let database = rusqlite::Connection::open(&file).unwrap();
    let rows: i64 = database.query_row("select count(*) from orders", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 0);
    // Windows keeps a file that is still open.
    _ = fs::remove_dir_all(folder);
}
