//! The query workspace in a real window that is not shown: `cargo test --features driver`
#![cfg(feature = "driver")]

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ElementId, Entity, MouseButton, Role, ScrollDelta, TestAppContext, Window,
    WindowHandle,
    base::Root,
    component::WindowExt as _,
    point, px, size,
    test::{ClickOptions, TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    connections::{Connection, ConnectionStore, Environment},
    view::{Workspace, workbench::Workbench},
    workbench::{
        saved::SavedQueries,
        session::{SavedTab, SavedTabs, Session, SessionFile, TableLook, TableName},
    },
};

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

/// A folder with one saved connection, to a SQLite file. It has two tables, because a single one opens by itself.
fn shop(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("swale-workbench-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("shop.db");
    let shop = rusqlite::Connection::open(&file).unwrap();
    let tables = "CREATE TABLE orders (id INTEGER PRIMARY KEY); INSERT INTO orders VALUES (7), (8);
        CREATE TABLE customers (id INTEGER PRIMARY KEY)";
    shop.execute_batch(tables).unwrap();
    let connection = Connection::new(
        "Shop".into(),
        swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(),
    );
    ConnectionStore::in_folder(folder.clone()).save(&[connection]).unwrap();
    folder
}

struct Shown {
    window: WindowHandle<Root>,
    workspace: Entity<Workspace>,
}

impl Shown {
    fn new(folder: &std::path::Path, cx: &mut TestAppContext) -> Self {
        let store = ConnectionStore::in_folder(folder.to_owned());
        let mut content = None;
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            let workspace = cx.new(|cx| Workspace::new(store, window, cx));
            content = Some(workspace.clone());
            Root::new(workspace, window, cx)
        });
        Self { window, workspace: content.unwrap() }
    }

    fn act(&self, cx: &mut TestAppContext, action: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.render_frame(cx);
            action(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn press(&self, keys: &'static str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.press(keys, cx));
    }

    fn write(&self, text: &'static str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    fn workbench(&self, cx: &mut TestAppContext) -> Option<Entity<Workbench>> {
        self.workspace.read_with(cx, |workspace, cx| Some(workspace.browser()?.read(cx).workbench().clone()))
    }

    fn tab_count(&self, cx: &mut TestAppContext) -> usize {
        self.workbench(cx)
            .map_or(0, |workbench| workbench.read_with(cx, |workbench, _| workbench.tab_count()))
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        let workbench = self.workbench(cx).unwrap();
        workbench.read_with(cx, |workbench, cx| {
            workbench.current_query().map(|query| query.read(cx).text(cx).to_string()).unwrap_or_default()
        })
    }

    fn answer_count(&self, cx: &mut TestAppContext) -> usize {
        let workbench = self.workbench(cx).unwrap();
        workbench.read_with(cx, |workbench, cx| {
            workbench.current_query().map_or(0, |query| query.read(cx).answer_count())
        })
    }

    fn is_on_screen(&self, id: impl Into<ElementId>, cx: &mut TestAppContext) -> bool {
        let mut is_found = false;
        self.act(cx, |window, _| is_found = window.try_find(id).is_some());
        is_found
    }
}

fn start(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    swale::secrets::keep_in_memory();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
}

#[gpui_kit::test]
async fn tabs_run_statements_and_come_back_at_the_next_start(cx: &mut TestAppContext) {
    let folder = shop("tabs");
    start(cx);
    let first = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| first.workbench(cx).is_some());

    first.press("secondary-t", cx);
    first.write("select 1; select id from orders; select nothing; select 4", cx);
    first.press("secondary-shift-enter", cx);
    wait_until(cx, "the answers", |cx| first.answer_count(cx) == 4);
    assert!(first.is_on_screen("query-error", cx), "the third statement cannot run");

    first.press("secondary-t", cx);
    first.write("select :id", cx);
    assert!(first.is_on_screen("parameter-id", cx));
    first.press("secondary-t", cx);
    // The overview is the first tab.
    assert_eq!(first.tab_count(cx), 4);
    first.press("secondary-w", cx);
    first.press("secondary-2", cx);
    assert!(first.text(cx).starts_with("select 1;"));
    first.press("secondary-/", cx);
    assert!(first.text(cx).starts_with("-- select 1;"));
    first.press("secondary-9", cx);
    assert_eq!(first.text(cx), "select :id");
    first.press("secondary-w", cx);
    first.press("secondary-shift-t", cx);
    assert_eq!(first.text(cx), "select :id");

    // The cross closes its tab, without pointing at it first.
    first.press("secondary-t", cx);
    assert_eq!(first.tab_count(cx), 4);
    first.act(cx, |window, cx| {
        let crosses = window.find_all_by_role(Role::Button);
        let is_cross =
            |id: &&ElementId| matches!(id, ElementId::NamedInteger(name, _) if name == "close-tab");
        let last = crosses.iter().filter_map(|button| button.path().last()).filter(is_cross).last();
        let last = last.expect("each tab has a cross").clone();
        window.click(last, cx);
    });
    assert_eq!(first.tab_count(cx), 3);

    // The middle button closes the tab under it, also one that is not in front. The other buttons do not.
    first.press("secondary-t", cx);
    first.press("secondary-1", cx);
    for (button, left) in [(MouseButton::Right, 4), (MouseButton::Middle, 3)] {
        first.act(cx, |window, cx| {
            let tabs = window.find_all_by_role(Role::Tab);
            let last = tabs.last().and_then(|tab| tab.path().last()).expect("a tab").clone();
            window.click_with_options(last, ClickOptions::new().with_button(button), cx);
        });
        assert_eq!(first.tab_count(cx), left);
        first.press("escape", cx);
    }
    first.press("secondary-9", cx);

    cx.executor().advance_clock(Duration::from_secs(2));
    let session = folder.join("session.json");
    wait_until(cx, "the session file", |_| {
        std::fs::read_to_string(&session).is_ok_and(|text| text.contains("select :id"))
    });
    let second = Shown::new(&folder, cx);
    wait_until(cx, "the tabs of the last start", |cx| second.tab_count(cx) == 2);
    assert_eq!(second.text(cx), "select :id");
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn the_search_stands_at_the_top_in_full_screen(cx: &mut TestAppContext) {
    let folder = shop("full-screen");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    let tops = |cx: &mut TestAppContext| {
        let mut tops = (px(0.), px(0.));
        shown.act(cx, |window, _| {
            tops = (window.find("search").bounds().top(), window.find("toggle-sidebar").bounds().top());
        });
        tops
    };
    let (search, connection) = tops(cx);
    assert!(connection < search, "the window buttons need the top");
    shown.act(cx, |window, _| window.toggle_fullscreen());
    let (search, connection) = tops(cx);
    assert!(search < px(12.) && search < connection, "the search is at {search:?}");
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn a_statement_that_changes_data_waits_for_its_review(cx: &mut TestAppContext) {
    let folder = shop("review");
    let store = ConnectionStore::in_folder(folder.clone());
    // A file on this computer is marked Development by itself, and nothing asks there.
    let connection = store.load().unwrap().remove(0);
    assert_eq!(connection.environment, Some(Environment::Development));
    store.save(&[Connection { environment: Some(Environment::Staging), ..connection }]).unwrap();
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    shown.press("secondary-t", cx);
    shown.write("select 1; delete from orders; select 3", cx);
    shown.press("secondary-shift-enter", cx);
    wait_until(cx, "the review", |cx| {
        let mut is_open = false;
        shown.act(cx, |window, cx| is_open = window.has_active_dialog(cx));
        is_open
    });
    // Neither of these keys says yes.
    shown.press("secondary-enter", cx);
    shown.press("enter", cx);
    shown.press("escape", cx);
    assert!(shown.is_on_screen("run-and-change", cx));
    // The button is only for the text that was refused.
    shown.write(" ", cx);
    assert!(!shown.is_on_screen("run-and-change", cx));
    let file = rusqlite::Connection::open(folder.join("shop.db")).unwrap();
    let count: i64 = file.query_row("SELECT count(*) FROM orders", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 2);
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

fn write_session(folder: &std::path::Path, connection_id: &str, tabs: SavedTabs) {
    let mut session = Session::default();
    session.open_connection = Some(connection_id.into());
    session.remember(connection_id, tabs);
    SessionFile::in_data_folder(folder).save(&session).unwrap();
}

fn saved_table(name: &str, look: TableLook) -> SavedTab {
    let table = TableName { database: String::new(), schema: "main".into(), name: name.into() };
    SavedTab::Table { table, look }
}

#[gpui_kit::test]
async fn a_start_brings_back_what_is_still_there_and_runs_nothing(cx: &mut TestAppContext) {
    let folder = shop("return");
    let store = ConnectionStore::in_folder(folder.clone());
    let connection = store.load().unwrap().remove(0);
    let query = SavedTab::Query {
        database: String::new(),
        text: "delete from orders".into(),
        saved_as: None,
        is_claudes: false,
    };
    let look = TableLook { filter: "id > 7".into(), ..TableLook::default() };
    let tabs = vec![saved_table("dropped", TableLook::default()), query, saved_table("orders", look)];
    write_session(&folder, &connection.id, SavedTabs { current: 1, tabs, ..SavedTabs::default() });

    start(cx);
    let shown = Shown::new(&folder, cx);
    let has_browser =
        |cx: &mut TestAppContext| shown.workspace.read_with(cx, |workspace, _| workspace.browser().is_some());
    // Clicked nothing. The dropped table is gone without a word.
    wait_until(cx, "the connection", |cx| has_browser(cx) && shown.tab_count(cx) == 2);
    assert_eq!(shown.text(cx), "delete from orders");
    assert_eq!(shown.answer_count(cx), 0);
    shown.act(cx, |window, cx| assert!(!window.has_active_dialog(cx)));

    shown.press("secondary-2", cx);
    wait_until(cx, "the filtered table", |cx| {
        let workbench = shown.workbench(cx).unwrap();
        workbench.read_with(cx, |workbench, cx| {
            workbench.current_table().and_then(|table| table.read(cx).loaded_rows(cx)) == Some(1)
        })
    });
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn a_table_opens_with_a_filter_that_does_not_work_any_more(cx: &mut TestAppContext) {
    let folder = shop("filter");
    let connection = ConnectionStore::in_folder(folder.clone()).load().unwrap().remove(0);
    let look = TableLook { filter: "gone = 1".into(), ..TableLook::default() };
    let tabs = vec![saved_table("orders", look)];
    write_session(&folder, &connection.id, SavedTabs { tabs, ..SavedTabs::default() });

    start(cx);
    let shown = Shown::new(&folder, cx);
    // The error stands above the rows.
    wait_until(cx, "every row", |cx| {
        let Some(workbench) = shown.workbench(cx) else { return false };
        workbench.read_with(cx, |workbench, cx| {
            workbench.current_table().and_then(|table| table.read(cx).loaded_rows(cx)) == Some(2)
        })
    });
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn a_reference_opens_its_row_in_the_tab_of_the_table(cx: &mut TestAppContext) {
    let folder = shop("reference");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    let workbench = shown.workbench(cx).unwrap();
    let before = shown.tab_count(cx);
    // The first opens the table, the second finds it open.
    for (filter, rows) in [("id = 7", 1), ("id > 0", 2)] {
        shown.act(cx, |window, cx| {
            let table = TableName { database: String::new(), schema: "main".into(), name: "orders".into() };
            workbench.update(cx, |workbench, cx| workbench.open_filtered(table, filter.into(), window, cx));
        });
        wait_until(cx, "the row", |cx| {
            workbench.read_with(cx, |workbench, cx| {
                workbench.current_table().and_then(|table| table.read(cx).loaded_rows(cx)) == Some(rows)
            })
        });
        assert_eq!(shown.tab_count(cx), before + 1);
    }
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn tabs_stay_when_the_connection_fails(cx: &mut TestAppContext) {
    let folder = shop("offline");
    // Nothing listens there.
    let mut connection = Connection::new("Away".into(), "postgres://nobody@127.0.0.1:1/shop".into());
    connection.environment = Some(Environment::Production);
    ConnectionStore::in_folder(folder.clone()).save(std::slice::from_ref(&connection)).unwrap();
    let query = SavedTab::Query {
        database: "shop".into(),
        text: "select 'kept'".into(),
        saved_as: None,
        is_claudes: true,
    };
    let saved = SavedTabs { database: "shop".into(), tabs: vec![query], ..SavedTabs::default() };
    write_session(&folder, &connection.id, saved.clone());

    start(cx);
    let shown = Shown::new(&folder, cx);
    // The window and its tabs are there before any answer.
    let tabs = shown.workspace.read_with(cx, |workspace, cx| {
        workspace.workbench(cx).map(|workbench| workbench.read(cx).tab_count())
    });
    assert_eq!(tabs, Some(1));
    wait_until(cx, "the reason", |cx| shown.is_on_screen("edit-failed", cx));
    let kept = shown.workspace.read_with(cx, |workspace, cx| {
        workspace.workbench(cx).map(|workbench| workbench.read(cx).saved_tabs(cx))
    });
    assert_eq!(kept, Some(saved));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn earlier_queries_can_be_opened_again(cx: &mut TestAppContext) {
    let folder = shop("history");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    shown.press("secondary-t", cx);
    shown.write("select 12345", cx);
    // SQLite has no plan to show, and the key does not run the statement instead.
    shown.press("secondary-e", cx);
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(shown.answer_count(cx), 0);
    shown.press("secondary-enter", cx);
    wait_until(cx, "the answer", |cx| shown.answer_count(cx) == 1);
    let written = || {
        let files = std::fs::read_dir(folder.join("history")).ok()?;
        let texts: Vec<_> =
            files.map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap()).collect();
        Some(texts.concat().contains("select 12345"))
    };
    wait_until(cx, "the history file", |_| written() == Some(true));

    shown.press("secondary-t", cx);
    shown.press("secondary-y", cx);
    shown.press("enter", cx);
    assert_eq!(shown.text(cx), "select 12345");
    shown.press("secondary-,", cx);
    shown.act(cx, |window, cx| assert!(window.has_active_dialog(cx), "the settings"));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn the_buttons_run_one_statement_or_all_and_a_pinned_answer_stays(cx: &mut TestAppContext) {
    let folder = shop("buttons");
    SavedQueries::in_data_folder(&folder).save("Reports/Orders", "select 'saved'").unwrap();
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    shown.press("secondary-t", cx);
    shown.write("-- first\nselect 1;\n\nselect 2;", cx);
    // Line 1 holds only a comment, so the first statement has its button on line 2.
    assert!(!shown.is_on_screen(("run-statement", 0_usize), cx));
    shown.act(cx, |window, cx| window.click(("run-statement", 3_usize), cx));
    wait_until(cx, "one answer", |cx| shown.answer_count(cx) == 1);
    shown.act(cx, |window, cx| window.click("pin-answer", cx));
    shown.act(cx, |window, cx| window.click("run-all", cx));
    wait_until(cx, "the pinned one and two more", |cx| shown.answer_count(cx) == 3);
    // Not pinned, so they make room.
    shown.act(cx, |window, cx| window.click(("run-statement", 1_usize), cx));
    wait_until(cx, "the pinned one and one more", |cx| shown.answer_count(cx) == 2);

    let workbench = shown.workbench(cx).unwrap();
    let recalled = workbench.read_with(cx, |workbench, _| workbench.recalled());
    let names: Vec<_> = recalled.iter().map(|query| query.name.as_ref()).collect();
    assert_eq!(names[0], "Reports/Orders");
    let saved = recalled[0].clone();
    shown.act(cx, |window, cx| {
        workbench.update(cx, |workbench, cx| workbench.open_recalled("", saved, window, cx));
    });
    assert_eq!(shown.text(cx), "select 'saved'");
    assert_eq!(shown.answer_count(cx), 0, "opening runs nothing");
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn many_tabs_scroll_and_leave_the_buttons_in_the_window(cx: &mut TestAppContext) {
    let folder = shop("many-tabs");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    for _ in 0..16 {
        shown.press("secondary-t", cx);
    }
    let crosses = |window: &Window| -> Vec<_> {
        let buttons = window.find_all_by_role(Role::Button);
        let is_cross = |id: &ElementId| matches!(id, ElementId::NamedInteger(name, _) if name == "close-tab");
        buttons.into_iter().filter(|button| button.path().last().is_some_and(is_cross)).collect()
    };
    shown.act(cx, |window, cx| {
        let ask = window.find("ask").bounds();
        assert!(ask.right() <= px(1200.), "Ask lies outside the window: {ask:?}");
        let tabs = crosses(window);
        let last = tabs.last().unwrap();
        assert!(last.bounds().right() < ask.left(), "the new tab is not in view: {:?}", last.bounds());
        assert!(tabs[0].bounds().right() < px(0.), "the tabs did not scroll");
        // A mouse wheel, which only turns one way.
        let last = last.path().last().unwrap().clone();
        window.scroll(last, ScrollDelta::Pixels(point(px(0.), px(5000.))), cx);
        window.render_frame(cx);
        assert!(crosses(window)[0].bounds().left() > px(0.), "the wheel does not move the tabs");
    });
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn the_diagram_opens_once_as_a_tab(cx: &mut TestAppContext) {
    let folder = shop("diagram");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());

    shown.press("secondary-shift-d", cx);
    wait_until(cx, "the diagram", |cx| shown.is_on_screen("diagram-menu", cx));
    // The overview is the first tab.
    assert_eq!(shown.tab_count(cx), 2);
    shown.press("secondary-shift-d", cx);
    assert_eq!(shown.tab_count(cx), 2);
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn columns_are_as_narrow_as_what_they_hold(cx: &mut TestAppContext) {
    let folder = shop("narrow");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    shown.press("secondary-t", cx);
    shown.write(
        "select 7 as id, 'yes' as a_longer_name, printf('%.60c', 'x') as text, printf('%.900c', 'x') as t",
        cx,
    );
    shown.press("secondary-enter", cx);
    wait_until(cx, "the answer", |cx| shown.answer_count(cx) == 1);
    let mut widths = Vec::new();
    shown.act(cx, |window, _| {
        widths = (0..4usize).map(|column| window.find(("col-header", column)).bounds().size.width).collect();
    });
    let [number, name, text, longest] = widths[..] else { panic!("four columns") };
    assert!(number < px(50.), "a number takes {number:?}");
    assert!(number < name && name < px(150.), "a name takes {name:?}");
    assert!(name < text && text <= longest, "values are cut: {text:?}");
    assert_eq!(longest, px(340.));
    _ = std::fs::remove_dir_all(folder);
}

#[gpui_kit::test]
async fn ids_are_short_until_someone_wants_them_whole(cx: &mut TestAppContext) {
    let folder = shop("codes");
    start(cx);
    let shown = Shown::new(&folder, cx);
    wait_until(cx, "the database", |cx| shown.workbench(cx).is_some());
    shown.press("secondary-t", cx);
    shown.write("select '9f0c12ab-34cd-4e56-8f90-0123456789ab' as id, 'Ankara' as city", cx);
    shown.press("secondary-enter", cx);
    wait_until(cx, "the answer", |cx| shown.answer_count(cx) == 1);
    let width = |cx: &mut TestAppContext| {
        let mut width = px(0.);
        shown.act(cx, |window, _| width = window.find(("col-header", 0usize)).bounds().size.width);
        width
    };
    let short = width(cx);
    assert!(short < px(110.), "an id takes {short:?}");
    let toggle = |cx: &mut TestAppContext| {
        shown.act(cx, |window, cx| window.click(("whole-values", 0usize), cx));
    };
    toggle(cx);
    let whole = width(cx);
    assert!(whole > px(230.), "a whole id takes {whole:?}");
    toggle(cx);
    assert_eq!(width(cx), short);
    _ = std::fs::remove_dir_all(folder);
}
