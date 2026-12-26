//! Practice databases, with the real files and the real window: `cargo test --features driver --test practice`
#![cfg(feature = "driver")]

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ElementId, TestAppContext, Window, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    connection_url::ConnectionUrl,
    connections::ConnectionStore,
    db::Server,
    guard::{Approval, NeedsApproval},
    practice::{self, Contents},
    secrets,
    view::Workspace,
};
use tokio::runtime::Runtime;

const MAX_ROWS: usize = 10;

/// Everything in this file happens in one test, because the data folder is set for the whole process.
fn use_own_data_folder() -> PathBuf {
    let folder = std::env::temp_dir().join(format!("swale-practice-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    folder
}

fn open(path: &Path, runtime: &Runtime) -> Arc<Server> {
    let url = ConnectionUrl::of_file(path).unwrap().to_url().unwrap();
    Arc::new(runtime.block_on(Server::connect(&url, None)).unwrap())
}

/// Runs a text that was approved.
fn change(
    text: &str,
    rows: Option<u64>,
    server: &Arc<Server>,
    runtime: &Runtime,
) -> anyhow::Result<Option<u64>> {
    let approval = Approval::for_test(server, &[text.to_owned()], rows);
    runtime.block_on(server.run_and_change(approval, MAX_ROWS)).map(|changed| changed.affected_rows)
}

fn count(path: &Path, query: &str) -> i64 {
    rusqlite::Connection::open(path).unwrap().query_row(query, [], |row| row.get(0)).unwrap()
}

#[gpui_kit::test]
async fn practice_files_are_told_apart_and_change_only_after_a_review(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = use_own_data_folder();
    // The test never touches the keychain of whoever runs it.
    secrets::keep_in_memory();
    swale::discovery::always_find(Vec::new());
    let runtime = Runtime::new().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });

    let made = practice::create("Tries/1", Contents::Nothing).unwrap();
    let file = practice::path_of(&made.url).unwrap();
    assert_eq!(file.file_name().unwrap(), "Tries_1.db");
    #[cfg(unix)]
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(made.environment_label(), "Practice");
    let server = open(&file, &runtime);
    let run = |text: &str| change(text, None, &server, &runtime);
    run("create table notes (id integer primary key, body text)").unwrap();
    assert_eq!(run("insert into notes (body) values ('a'), ('b')").unwrap(), Some(2));
    assert_eq!(run("update notes set body = 'c'").unwrap(), Some(2));
    run("vacuum").unwrap();
    run("create table gone (id); drop table gone").unwrap();
    assert_eq!(count(&file, "select count(*) from notes where body = 'c'"), 2);
    assert!(run("begin; delete from notes").is_err());
    assert_eq!(count(&file, "select count(*) from notes"), 2, "an open transaction was saved");
    // The person saw another number of rows.
    assert!(change("delete from notes", Some(1), &server, &runtime).is_err());
    assert_eq!(count(&file, "select count(*) from notes"), 2);
    assert_eq!(change("delete from notes where id = 1", Some(1), &server, &runtime).unwrap(), Some(1));

    // An approval for one file reaches no other, also not hidden behind a harmless statement.
    let target = folder.join("escaped.db");
    for text in [
        format!("attach '{}' as other", target.display()),
        format!("create table x (id); attach '{}' as other", target.display()),
        format!("vacuum into '{}'", target.display()),
        "select load_extension('evil')".to_owned(),
        "insert into notes (body) values (load_extension('evil'))".to_owned(),
        "pragma temp_store_directory = '/tmp'".to_owned(),
    ] {
        assert!(run(&text).is_err(), "{text} ran");
        assert!(!target.exists());
    }

    // Nothing changes without an approval.
    for text in ["create table x (id)", "insert into notes (body) values ('x')", "drop table notes"] {
        let refused = runtime.block_on(server.run(text, MAX_ROWS)).unwrap_err();
        assert!(refused.is::<NeedsApproval>(), "{refused:#}");
    }

    // A file elsewhere, and every way to make it look like one in the folder.
    let elsewhere = folder.join("real.db");
    fs::copy(&file, &elsewhere).unwrap();
    let practice_folder = file.parent().unwrap().to_owned();
    let link = practice_folder.join("link.db");
    #[cfg(unix)]
    symlink(&elsewhere, &link).unwrap();
    let twin = practice_folder.join("twin.db");
    fs::hard_link(&elsewhere, &twin).unwrap();
    fs::create_dir(practice_folder.join("inner")).unwrap();
    let around = practice_folder.join("inner/../../real.db");
    for path in [&elsewhere, &link, &twin, &around] {
        assert!(!practice::holds(path), "{}", path.display());
        assert!(practice::start_over(path).is_err() && practice::move_to_trash(path).is_err());
    }
    assert_eq!(count(&elsewhere, "select count(*) from notes"), 1);

    // A folder that is itself a link counts for nothing.
    #[cfg(unix)]
    {
        let real_folder = folder.join("other folder");
        fs::rename(&practice_folder, &real_folder).unwrap();
        symlink(&real_folder, &practice_folder).unwrap();
        assert!(!practice::holds(&file));
        fs::remove_file(&practice_folder).unwrap();
    }

    use_the_window(&folder, cx);
    // Windows keeps a file that is still open.
    _ = fs::remove_dir_all(folder);
}

/// Makes a shop, changes it, copies it and empties it, all by clicks and keys.
fn use_the_window(folder: &Path, cx: &mut TestAppContext) {
    let store = || ConnectionStore::in_folder(folder.to_owned());
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store(), window, cx));
        Root::new(workspace, window, cx)
    });
    let shop = folder.join("practice/Practice.db");
    in_window(window, cx, |window, cx| window.click("new-practice", cx));
    in_window(window, cx, |window, cx| window.click("sample-data", cx));
    in_window(window, cx, |window, cx| window.click("create-practice", cx));
    wait_until(cx, "the shop", |cx| is_on_screen(window, "pages", cx));
    assert_eq!(count(&shop, "select count(*) from order_lines"), 650);
    assert_eq!(count(&shop, "select count(*) from pragma_foreign_key_check"), 0);

    choose_in_menu(window, "pages", "New query", cx);
    in_window(window, cx, |window, cx| window.input("delete from order_lines", cx));
    in_window(window, cx, |window, cx| window.press("secondary-enter", cx));
    wait_until(cx, "the review", |cx| is_on_screen(window, "confirm-change", cx));
    assert_eq!(count(&shop, "select count(*) from order_lines"), 650);
    if is_on_screen(window, "destroyed-name", cx) {
        in_window(window, cx, |window, cx| {
            window.click("destroyed-name", cx);
            window.input("Practice", cx);
        });
    }
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    wait_until(cx, "the delete", |_| count(&shop, "select count(*) from order_lines") == 0);

    choose_in_menu(window, "connection-menu", "Duplicate", cx);
    let copy = folder.join("practice/Practice copy.db");
    wait_until(cx, "the copy", |_| store().load().unwrap().len() == 2);
    assert_eq!(count(&copy, "select count(*) from customers"), 100);
    wait_until(cx, "the open copy", |cx| is_on_screen(window, "pages", cx));

    choose_in_menu(window, "connection-menu", "Start over…", cx);
    in_window(window, cx, |window, cx| window.press("enter", cx));
    assert!(!is_on_screen(window, "start-over", cx), "Enter did not cancel");
    choose_in_menu(window, "connection-menu", "Start over…", cx);
    for keys in ["shift-tab", "enter", "tab", "enter"] {
        in_window(window, cx, |window, cx| window.press(keys, cx));
    }
    cx.run_until_parked();
    assert_eq!(count(&copy, "select count(*) from customers"), 100, "Enter confirmed it");
    if !is_on_screen(window, "start-over", cx) {
        choose_in_menu(window, "connection-menu", "Start over…", cx);
    }
    in_window(window, cx, |window, cx| window.click("start-over", cx));
    wait_until(cx, "the empty copy", |_| count(&copy, "select count(*) from sqlite_schema") == 0);
    assert_eq!(count(&shop, "select count(*) from customers"), 100);
}

fn choose_in_menu(
    window: WindowHandle<Root>,
    menu: &'static str,
    label: &'static str,
    cx: &mut TestAppContext,
) {
    in_window(window, cx, |window, cx| window.click(menu, cx));
    in_window(window, cx, |window, cx| {
        let items = window.find_all_by_role(gpui_kit::Role::MenuItem);
        let item = items.iter().find(|item| item.label() == Some(label)).expect(label);
        let id = item.path().last().unwrap().clone();
        window.within("popup-menu").click(id, cx);
    });
}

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
