//! What the menu beside "Add connection" saves: `cargo test --features driver --test connections_menu`
// iCloud Keychain is only there on a Mac.
#![cfg(all(feature = "driver", target_os = "macos"))]

use std::{fs, time::Duration};

use gpui_kit::{
    AppContext as _, ElementId, TestAppContext, Window, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    cloud,
    connections::{ClientAccess, Connection, ConnectionStore, Environment},
    secrets::{self, Credentials, Secret},
    view::Workspace,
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

fn wait_until(cx: &mut TestAppContext, what: &str, mut is_done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..200 {
        if is_done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
        cx.run_until_parked();
    }
    panic!("waited 10 seconds for {what}");
}

fn click(window: WindowHandle<Root>, id: impl Into<ElementId>, cx: &mut TestAppContext) {
    in_window(window, cx, |window, cx| window.click(id, cx));
}

#[gpui_kit::test]
async fn the_menu_of_the_connections_saves_what_the_person_allows(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    secrets::keep_in_memory();
    cloud::keep_in_memory();
    let folder = std::env::temp_dir().join(format!("swale-connections-menu-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let store = || ConnectionStore::in_folder(folder.clone());
    let connection = Connection {
        environment: Some(Environment::Development),
        ..Connection::new("Lab".into(), "postgres://app@lab.example/shop".into())
    };
    let credentials = Credentials { password: Some(Secret::new("hunter2".into())), options: Vec::new() };
    secrets::save(&connection, &credentials).unwrap();
    store().save(&[connection]).unwrap();
    cx.update(|cx| {
        cx.set_global(swale::runtime::build().unwrap());
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
    });
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store(), window, cx));
        // The only connection opens by itself.
        workspace.update(cx, |workspace, cx| workspace.show_connections(window, cx));
        Root::new(workspace, window, cx)
    });
    let choose = |label: &'static str, cx: &mut TestAppContext| {
        click(window, "connections-menu", cx);
        in_window(window, cx, |window, cx| {
            let items = window.find_all_by_role(gpui_kit::Role::MenuItem);
            let labels: Vec<_> = items.iter().map(|item| item.label().map(str::to_owned)).collect();
            let item = items
                .iter()
                .find(|item| item.label() == Some(label))
                .unwrap_or_else(|| panic!("no {label}, only {labels:?}"));
            let id = item.path().last().unwrap().clone();
            window.within("popup-menu").click(id, cx);
        });
    };
    choose("iCloud Keychain…", cx);
    wait_until(cx, "the copy", |cx| {
        let is_saved = || store().load().unwrap()[0].is_in_icloud;
        // Another click on a switch that is on asks whether to turn it off, and that question stays in the way.
        if !is_saved() {
            click(window, ("in-icloud", 0_usize), cx);
        }
        is_saved()
    });
    assert_eq!(cloud::list().unwrap().len(), 1);
    in_window(window, cx, |window, cx| window.press("escape", cx));

    choose("AI clients…", cx);
    in_window(window, cx, |window, cx| {
        let choices = window.find_all_by_role(gpui_kit::Role::RadioButton);
        let structure = choices.iter().find(|choice| choice.label() == Some("Structure")).unwrap();
        let [.., group, choice] = structure.path() else { panic!("a choice without a group") };
        let (group, choice) = (group.clone(), choice.clone());
        window.within(group).click(choice, cx);
    });
    let saved = store().load().unwrap().remove(0);
    assert_eq!(saved.client_access, ClientAccess::Structure);
    assert!(saved.is_in_icloud, "one switch undid the other");
    fs::remove_dir_all(&folder).unwrap();
}
