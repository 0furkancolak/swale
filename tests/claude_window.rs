//! A program beside a query, with a script in its place: it reads what it is asked and writes the file.
#![cfg(all(unix, feature = "driver"))]

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, Entity, TestAppContext, Window, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    assistant::{Reach, program::Agent},
    connection_url::ConnectionUrl,
    connections::{Connection, ConnectionStore},
    mcp::asks::{self, Ask},
    view::Workspace,
};

/// Waits for a line after each answer, as the programs do. The last argument is the request.
const PROGRAM: &str = r#"#!/bin/sh
for last; do :; done
ask=$(echo "$last" | sed 's/.*Do what \(.*\) asks\./\1/')
[ -z "$ANTHROPIC_API_KEY$OPENAI_API_KEY" ] || exit 1
grep -q 'orders' .swale/about-*.md || exit 1
while :; do
    file=$(sed -n 's/^The query is in the file `\(.*\)`\.$/\1/p' "$ask")
    request=$(sed -n 's/^Request: //p' "$ask")
    printf 'select 1 -- %s' "$request" > "$file"
    read -r answer || exit
done
"#;

struct Shown {
    window: WindowHandle<Root>,
    workspace: Entity<Workspace>,
}

impl Shown {
    fn act(&self, cx: &mut TestAppContext, action: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window.into(), |_, window, cx| {
            window.render_frame(cx);
            action(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn click(&self, id: &'static str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.click(id, cx));
    }

    fn press(&self, keys: &'static str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.press(keys, cx));
    }

    fn write(&self, text: &'static str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    fn is_on_screen(&self, id: &'static str, cx: &mut TestAppContext) -> bool {
        let mut is_found = false;
        self.act(cx, |window, _| is_found = window.try_find(id).is_some());
        is_found
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        self.workspace
            .read_with(cx, |workspace, cx| {
                let workbench = workspace.browser()?.read(cx).workbench().read(cx);
                Some(workbench.current_query()?.read(cx).text(cx).to_string())
            })
            .unwrap_or_default()
    }
}

fn wait_until(cx: &mut TestAppContext, what: &str, mut is_done: impl FnMut(&mut TestAppContext) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        // The file is looked at every half a second of the test's own clock.
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        if is_done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui_kit::test]
async fn a_program_writes_the_file_of_the_query(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = std::env::temp_dir().join(format!("swale-claude-window-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    swale::secrets::keep_in_memory();
    // The published app does not open Claude, also when an earlier build noted that choice.
    let has_claude = cfg!(feature = "own-claude");
    let agent = if has_claude { Agent::Claude } else { Agent::Codex };
    let program = folder.join("program");
    fs::write(&program, PROGRAM).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    Agent::Claude.choose(&program).unwrap();
    Reach::Program(Agent::Claude).save().unwrap();
    assert_eq!(Reach::load() == Reach::Program(Agent::Claude), has_claude);
    agent.choose(&program).unwrap();
    Reach::Program(agent).save().unwrap();
    let file = folder.join("shop.db");
    let tables =
        "CREATE TABLE orders (id INTEGER PRIMARY KEY); CREATE TABLE customers (id INTEGER PRIMARY KEY)";
    rusqlite::Connection::open(&file).unwrap().execute_batch(tables).unwrap();
    let url = ConnectionUrl::of_file(&file).unwrap().to_url().unwrap();
    let connection = Connection::new("Shop".into(), url);
    let connection_id = connection.id.clone();
    ConnectionStore::in_folder(folder.clone()).save(&[connection]).unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    let mut content = None;
    let window = cx.open_window(size(px(1400.), px(900.)), |window, cx| {
        let store = ConnectionStore::in_folder(folder.clone());
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        content = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let shown = Shown { window, workspace: content.unwrap() };
    wait_until(cx, "the database", |cx| {
        shown.workspace.read_with(cx, |workspace, _| workspace.browser().is_some())
    });

    shown.press("secondary-t", cx);
    assert!(shown.is_on_screen("query-files", cx));
    shown.write("select 0", cx);
    shown.click("ask-claude", cx);
    shown.write("first", cx);
    shown.press("enter", cx);
    wait_until(cx, "the answer", |cx| shown.text(cx) == "select 1 -- first");
    assert!(shown.is_on_screen("terminal", cx));
    assert!(!shown.is_on_screen("claude-key", cx));
    let queries = folder.join("queries");
    let saved = || {
        let files = fs::read_dir(&queries).unwrap().map(|file| file.unwrap().path());
        files.filter(|file| file.extension().is_some_and(|ending| ending == "sql")).collect::<Vec<_>>()
    };
    assert_eq!(saved().len(), 1, "the query became a file");

    // The same program gets the next one.
    shown.click("ask-claude", cx);
    shown.write("second", cx);
    shown.press("enter", cx);
    wait_until(cx, "the second answer", |cx| shown.text(cx) == "select 1 -- second");

    // It has Swale beside it. What it wants to read waits for the person.
    let bridge = fs::read_dir(queries.join(".swale")).unwrap().map(|file| file.unwrap());
    let bridge = bridge.filter(|file| file.file_name().to_string_lossy().starts_with("bridge-")).count();
    assert_eq!(bridge, usize::from(has_claude), "Codex gets it as an argument");
    for (button, is_allowed) in [("allow-rows", true), ("refuse-rows", false)] {
        let asks = asks::folder_in(&folder);
        let ask = Ask::new(connection_id.clone(), String::new(), "orders".into(), "Claude".into());
        let waiting = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(asks::wait(&asks, &ask)).is_ok()
        });
        let is_shown = |window: &mut Window| window.try_find((button, 0_usize)).is_some();
        wait_until(cx, "the question", |cx| {
            let mut is_found = false;
            shown.act(cx, |window, _| is_found = is_shown(window));
            is_found
        });
        shown.act(cx, |window, cx| window.click((button, 0_usize), cx));
        assert_eq!(waiting.join().unwrap(), is_allowed, "{button}");
    }

    // Nothing that the person wrote is lost.
    shown.act(cx, |window, cx| {
        window.within("query-panes").click("input-state", cx);
    });
    shown.write("mine ", cx);
    let mine = shown.text(cx);
    fs::write(&saved()[0], "select 2").unwrap();
    wait_until(cx, "the choice", |cx| shown.is_on_screen("take-text-of-file", cx));
    assert_eq!(shown.text(cx), mine);
    shown.click("take-text-of-file", cx);
    assert_eq!(shown.text(cx), "select 2");

    shown.click("close-claude", cx);
    assert!(!shown.is_on_screen("terminal", cx));
    wait_until(cx, "the end", |_| fs::read_dir(queries.join(".swale")).unwrap().count() == 0);

    // A new query is no file yet, and the first one goes back to its own tab.
    shown.click("new-query-file", cx);
    assert_eq!((shown.text(cx).as_str(), saved().len()), ("", 1));
    assert!(shown.is_on_screen("unsaved-query", cx));
    shown.write("typed at once", cx);
    assert_eq!(shown.text(cx), "typed at once", "the editor has no room or no focus");
    shown.act(cx, |window, cx| {
        let first = window.find_all_by_role(gpui_kit::Role::Button);
        let first = first.iter().find(|file| file.label().is_some_and(|name| name.starts_with("Query ")));
        window.click(first.and_then(|file| file.path().last()).unwrap().clone(), cx);
    });
    assert_eq!(shown.text(cx), "select 2");
    fs::remove_dir_all(folder).unwrap();
}
