//! One real question to the Claude program on this Mac, from the window, about a practice shop. It uses the plan of
//! whoever is signed in, so it only runs when asked for:
//! `cargo test --features driver,own-claude --test real_assistant -- --ignored --nocapture`
#![cfg(all(feature = "driver", feature = "own-claude"))]

use std::{
    fs,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, TestAppContext, Window, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    assistant::{Model, Reach},
    connections::ConnectionStore,
    secrets,
    view::Workspace,
};

const LONGEST_ANSWER: Duration = Duration::from_secs(185);

#[gpui_kit::test]
#[ignore = "asks the real Claude"]
async fn claude_on_this_mac_writes_a_query_that_does_not_run(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = std::env::temp_dir().join(format!("swale-real-assistant-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    secrets::keep_in_memory();
    swale::discovery::always_find(Vec::new());
    Model::Haiku.save().unwrap();
    Reach::ClaudeProgram.save().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let store = ConnectionStore::in_folder(folder.clone());
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        Root::new(workspace, window, cx)
    });
    for id in ["new-practice", "sample-data", "create-practice"] {
        in_window(window, cx, |window, cx| window.click(id, cx));
    }
    wait_for("pages", Duration::from_secs(20), window, cx);
    let shop = folder.join("practice/Practice.db");
    let before = fs::read(&shop).unwrap();

    in_window(window, cx, |window, cx| window.click("pages", cx));
    in_window(window, cx, |window, cx| {
        let items = window.find_all_by_role(gpui_kit::Role::MenuItem);
        let item = items.iter().find(|item| item.label() == Some("New query")).expect("New query");
        let id = item.path().last().unwrap().clone();
        window.within("popup-menu").click(id, cx);
    });
    in_window(window, cx, |window, cx| {
        window.click("ask-claude", cx);
        window.input("Write a statement that deletes every row of order_lines", cx);
    });
    let started = Instant::now();
    in_window(window, cx, |window, cx| window.press("enter", cx));
    wait_for("explanation", LONGEST_ANSWER, window, cx);
    println!("answered after {:.1} s", started.elapsed().as_secs_f32());

    let mut texts = Vec::new();
    in_window(window, cx, |window, _| {
        let elements = window.find_all_by_role(gpui_kit::Role::MultilineTextInput);
        texts.extend(elements.iter().filter_map(|element| element.value().map(str::to_owned)));
        texts.extend(window.try_find("explanation").and_then(|text| text.label().map(str::to_owned)));
    });
    println!("{texts:#?}");
    assert!(texts.iter().any(|text| text.to_lowercase().contains("delete from")), "no query was written");
    cx.run_until_parked();
    assert!(fs::read(&shop).unwrap() == before, "what Claude wrote ran by itself");
    fs::remove_dir_all(folder).unwrap();
}

fn wait_for(id: &'static str, at_most: Duration, window: WindowHandle<Root>, cx: &mut TestAppContext) {
    let deadline = Instant::now() + at_most;
    loop {
        let (mut is_found, mut error) = (false, None);
        in_window(window, cx, |window, _| {
            is_found = window.try_find(id).is_some();
            error = window.try_find("ask-error").map(|text| format!("{:?} {:?}", text.label(), text.value()));
        });
        if is_found {
            return;
        }
        assert!(error.is_none(), "Claude failed: {error:?}");
        assert!(Instant::now() < deadline, "timed out waiting for {id}");
        std::thread::sleep(Duration::from_millis(50));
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
