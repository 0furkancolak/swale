//! Diagrams and designs in the real window: `cargo test --features driver --test diagram_window`
#![cfg(feature = "driver")]

use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ElementId, Entity, TestAppContext, Window, WindowHandle, base::Root, point, px,
    size, test::TestWindowExt as _,
};
use swale::{
    connections::{Connection, Environment},
    db::Server,
    diagram::{claude::Proposal, dbml::read, model::Name, store},
    guard::Place,
    view::{
        approval,
        diagram::{Canvas, DesignView, DiagramScreen},
    },
};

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

fn click(window: WindowHandle<Root>, id: impl Into<ElementId>, cx: &mut TestAppContext) {
    in_window(window, cx, |window, cx| window.click(id, cx));
}

fn open_window(server: &Arc<Server>, cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<DiagramScreen>) {
    let connection = Connection {
        environment: Some(Environment::Development),
        ..Connection::new("Shop".into(), "sqlite:///shop.db".into())
    };
    cx.update(|cx| approval::opened(server, Place::new(connection, String::new()), cx));
    let mut content = None;
    let window = cx.open_window(size(px(1280.), px(800.)), |window, cx| {
        let screen = cx.new(|cx| DiagramScreen::of_database(server.clone(), "Test/shop".into(), window, cx));
        content = Some(screen.clone());
        Root::new(screen, window, cx)
    });
    (window, content.unwrap())
}

fn canvas_of(screen: &Entity<DiagramScreen>, cx: &mut TestAppContext) -> Entity<Canvas> {
    screen.read_with(cx, |screen, cx| screen.canvas(cx)).expect("a diagram on screen")
}

fn open_file(file: &Path, sql: &str) -> Arc<Server> {
    rusqlite::Connection::open(file).unwrap().execute_batch(sql).unwrap();
    let url = swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    Arc::new(runtime.block_on(Server::connect(&url, None)).unwrap())
}

/// Everything is one test, because the data folder is set for the whole process.
#[gpui_kit::test]
fn a_database_becomes_a_design_and_the_design_a_database(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = std::env::temp_dir().join(format!("swale-diagram-window-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    let shop = "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers (id))";
    let file = folder.join("shop.db");
    let server = open_file(&file, shop);
    let (window, screen) = open_window(&server, cx);
    wait_until(cx, "the diagram", |cx| screen.read_with(cx, |screen, cx| screen.canvas(cx).is_some()));

    moves_a_table(window, &screen, cx);
    finds_a_table(window, &screen, cx);
    in_window(window, cx, |window, cx| {
        screen.update(cx, |screen, cx| screen.create_from_database(window, cx));
    });
    let design = screen.read_with(cx, |screen, _| screen.design().cloned()).expect("a design");
    writes_what_is_drawn(window, &screen, &design, cx);
    waits_for_a_yes_to_a_proposal(window, &design, cx);
    changes_the_database_after_the_review(window, &file, cx);

    draws_two_hundred_tables(&folder, cx);
    // Windows keeps a file that is still open.
    _ = fs::remove_dir_all(folder);
}

fn moves_a_table(window: WindowHandle<Root>, screen: &Entity<DiagramScreen>, cx: &mut TestAppContext) {
    let canvas = canvas_of(screen, cx);
    in_window(window, cx, |_, _| {});
    let orders = Name::plain("orders");
    let from = canvas.read_with(cx, |canvas, _| {
        assert_eq!((canvas.drawing().cards.len(), canvas.drawing().lines.len()), (2, 1));
        canvas.on_screen(&orders, None).unwrap()
    });
    in_window(window, cx, |window, cx| window.drag(from, from + point(px(60.), px(90.)), cx));
    let now = canvas.read_with(cx, |canvas, _| canvas.on_screen(&orders, None).unwrap());
    assert!((now.y - from.y - px(90.)).abs() < px(2.), "{from:?} went to {now:?}");
    let saved = || store::load_places("database/Test/shop").get("orders").copied();
    wait_until(cx, "the saved place", |_| saved().is_some());
}

fn finds_a_table(window: WindowHandle<Root>, screen: &Entity<DiagramScreen>, cx: &mut TestAppContext) {
    let canvas = canvas_of(screen, cx);
    let before = canvas.read_with(cx, |canvas, _| canvas.on_screen(&Name::plain("customers"), None));
    click(window, "find-in-diagram", cx);
    in_window(window, cx, |window, cx| window.input("custom", cx));
    in_window(window, cx, |_, _| {});
    let after = canvas.read_with(cx, |canvas, _| canvas.on_screen(&Name::plain("customers"), None));
    assert_ne!(before, after, "the table did not come to the middle");
}

fn writes_what_is_drawn(
    window: WindowHandle<Root>,
    screen: &Entity<DiagramScreen>,
    design: &Entity<DesignView>,
    cx: &mut TestAppContext,
) {
    let text = |cx: &mut TestAppContext| design.read_with(cx, |design, cx| design.text(cx).to_string());
    let first = text(cx);
    assert!(first.contains("Table orders") && first.contains("Ref"), "{first}");
    click(window, "add-table", cx);
    assert!(text(cx).contains("Table table_1 {"));

    let canvas = canvas_of(screen, cx);
    canvas.update(cx, |canvas, cx| canvas.fit(cx));
    in_window(window, cx, |_, _| {});
    let ends = canvas.read_with(cx, |canvas, _| {
        let place = |table: &str, row| canvas.on_screen(&Name::plain(table), Some(row)).unwrap();
        (place("customers", 1), place("table_1", 0))
    });
    in_window(window, cx, |window, cx| window.drag(ends.0, ends.1, cx));
    assert!(text(cx).contains("Ref: customers.name > table_1.id"), "{}", text(cx));

    // The focus is on the canvas now, and undo still reaches the text.
    in_window(window, cx, |window, cx| window.press("secondary-z", cx));
    in_window(window, cx, |window, cx| window.press("secondary-z", cx));
    assert_eq!(text(cx), first);
}

fn waits_for_a_yes_to_a_proposal(
    window: WindowHandle<Root>,
    design: &Entity<DesignView>,
    cx: &mut TestAppContext,
) {
    let text = |cx: &mut TestAppContext| design.read_with(cx, |design, cx| design.text(cx).to_string());
    let before = text(cx);
    let proposed = "Table customers {\n  id integer [pk, increment]\n  name text\n  city text\n}\n\n\
        Table orders {\n  id integer [pk, increment]\n  customer_id integer [ref: > customers.id]\n}\n\n\
        Table parcels {\n  id integer [pk]\n}\n";
    let proposal = || Proposal {
        text: proposed.into(),
        design: read(proposed).unwrap().design,
        explanation: "Adds parcels.".into(),
    };
    let show = |cx: &mut TestAppContext| {
        in_window(window, cx, |window, cx| {
            design.update(cx, |design, cx| design.show_proposal(proposal(), window, cx));
        });
    };
    show(cx);
    assert!(is_on_screen(window, "reject-design", cx));
    for key in ["enter", "space", "secondary-enter", "secondary-z"] {
        in_window(window, cx, |window, cx| window.press(key, cx));
    }
    assert_eq!(text(cx), before, "a key accepted the proposal or changed the text");
    click(window, "reject-design", cx);
    assert!(!is_on_screen(window, "reject-design", cx) && text(cx) == before);
    show(cx);
    click(window, "accept-design", cx);
    assert_eq!(text(cx), proposed);
}

fn changes_the_database_after_the_review(window: WindowHandle<Root>, file: &Path, cx: &mut TestAppContext) {
    let tables = || {
        let database = rusqlite::Connection::open(file).unwrap();
        let count = "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name = 'parcels'";
        database.query_row(count, [], |row| row.get::<_, i64>(0)).unwrap()
    };
    click(window, "show-changes", cx);
    wait_until(cx, "the steps", |cx| is_on_screen(window, ("step", 0_usize), cx));
    click(window, "review-changes", cx);
    assert!(is_on_screen(window, "accept-loss", cx), "no warning opened");
    in_window(window, cx, |window, cx| window.press("enter", cx));
    assert!(!is_on_screen(window, "confirm-change", cx) && tables() == 0, "something went on without a yes");
    click(window, "review-changes", cx);
    click(window, "accept-loss", cx);
    click(window, "confirm-change", cx);
    assert_eq!(tables(), 0, "something ran without the name");
    click(window, "destroyed-name", cx);
    in_window(window, cx, |window, cx| window.input("Shop", cx));
    click(window, "confirm-change", cx);
    wait_until(cx, "the new table", |_| tables() == 1);
    wait_until(cx, "no steps left", |cx| !is_on_screen(window, ("step", 0_usize), cx));
}

fn draws_two_hundred_tables(folder: &Path, cx: &mut TestAppContext) {
    let tables = (0..200).map(|table| {
        let columns: String = (0..12).map(|column| format!(", column_{column} TEXT")).collect();
        let other = table / 3;
        format!("CREATE TABLE table_{table} (id INTEGER PRIMARY KEY, other INTEGER REFERENCES table_{other} (id){columns});")
    });
    let server = open_file(&folder.join("large.db"), &tables.collect::<String>());
    let (window, screen) = open_window(&server, cx);
    wait_until(cx, "the large diagram", |cx| screen.read_with(cx, |screen, cx| screen.canvas(cx).is_some()));
    let canvas = canvas_of(&screen, cx);
    for (what, zoom) in [("all of it", 1.), ("from near", 40.)] {
        canvas.update(cx, |canvas, cx| canvas.zoom_by(zoom, cx));
        let mut slowest = Duration::ZERO;
        for frame in 0..10 {
            in_window(window, cx, |_, _| {});
            let paint = canvas.update(cx, |canvas, cx| {
                cx.notify();
                canvas.last_paint()
            });
            // The first one also shapes every text.
            if frame > 0 {
                slowest = slowest.max(paint);
            }
        }
        let zoom = canvas.read_with(cx, |canvas, _| canvas.zoom());
        eprintln!("200 tables, {what}, zoom {zoom:.2}: {slowest:?} for a frame");
        assert!(slowest < Duration::from_millis(100), "{slowest:?}");
    }
}
