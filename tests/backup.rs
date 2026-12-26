//! The encrypted backup and the iCloud dialog, without the real keychain and without iCloud:
//! `cargo test --features driver --test backup`
#![cfg(feature = "driver")]

use std::{cell::RefCell, fs, rc::Rc, time::Duration};

use gpui_kit::{
    AppContext as _, ElementId, TestAppContext, Window, WindowHandle, base::Root, div, px, size,
    test::TestWindowExt as _,
};
use swale::{
    backup::{self, Effect, Entry},
    connections::{ClientAccess, Connection, Environment},
    secrets::{self, Credentials, Secret},
    view::{TakenOver, open_export, open_import},
};
#[cfg(target_os = "macos")]
use swale::{
    cloud,
    view::{ICloudChanged, open_icloud},
};

const PASSPHRASE: &str = "four words are better";

fn secret(text: &str) -> Secret {
    Secret::new(text.to_owned())
}

fn entry(name: &str, environment: Environment) -> Entry {
    let connection = Connection {
        environment: Some(environment),
        client_access: ClientAccess::Rows,
        ..Connection::new(name.into(), format!("postgres://app@{}.example/shop", name.to_lowercase()))
    };
    let options = vec![("sslpassword".to_owned(), secret("hidden-option"))];
    Entry { connection, credentials: Credentials { password: Some(secret("hunter2")), options } }
}

#[test]
fn only_the_passphrase_opens_the_file() {
    let shop = entry("Shop", Environment::Production);
    let file = backup::encrypt(std::slice::from_ref(&shop), &secret(PASSPHRASE)).unwrap();
    let raw = String::from_utf8_lossy(&file);
    for hidden in ["hunter2", "hidden-option", "sslpassword", "Shop", "shop.example"] {
        assert!(!raw.contains(hidden), "{hidden} can be read in the file");
    }

    let read = backup::decrypt(&file, &secret(PASSPHRASE)).unwrap();
    assert_eq!(read[0].credentials, shop.credentials);
    assert_eq!(read[0].connection.environment, Some(Environment::Production));
    assert_eq!(read[0].connection.client_access, ClientAccess::Nothing, "a permission came along");

    assert!(backup::decrypt(&file, &secret("four words are worse")).is_err());
    for position in [30, file.len() / 2, file.len() - 1] {
        let mut changed = file.clone();
        changed[position] ^= 1;
        assert!(backup::decrypt(&changed, &secret(PASSPHRASE)).is_err(), "byte {position} was changed");
    }
    assert!(backup::decrypt(&file[..file.len() - 10], &secret(PASSPHRASE)).is_err());
    assert!(backup::decrypt(b"not a backup", &secret(PASSPHRASE)).is_err());
    assert!(backup::encrypt(&[shop], &secret("short")).is_err());
}

#[test]
fn a_file_cannot_name_another_item_of_the_keychain() {
    let mut other = entry("Shop", Environment::Staging);
    other.connection.id = "undo-key".into();
    let file = backup::encrypt(&[other], &secret(PASSPHRASE)).unwrap();
    assert!(backup::decrypt(&file, &secret(PASSPHRASE)).is_err());
}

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

fn is_on_screen(window: WindowHandle<Root>, id: impl Into<ElementId>, cx: &mut TestAppContext) -> bool {
    in_window(window, cx, |window, _| window.try_find(id).is_some())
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

fn type_into(window: WindowHandle<Root>, id: &'static str, text: &str, cx: &mut TestAppContext) {
    in_window(window, cx, |window, cx| {
        window.click(id, cx);
        window.press("secondary-a", cx);
        window.input(text, cx);
    });
}

#[gpui_kit::test]
async fn the_dialogs_ask_before_anything_leaves_or_is_replaced(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    secrets::keep_in_memory();
    #[cfg(target_os = "macos")]
    cloud::keep_in_memory();
    let folder = std::env::temp_dir().join(format!("swale-backup-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("backup.age");
    let shop = entry("Shop", Environment::Production);
    let lab = entry("Lab", Environment::Development);
    for entry in [&shop, &lab] {
        secrets::save(&entry.connection, &entry.credentials).unwrap();
    }
    let connections = vec![shop.connection.clone(), lab.connection.clone()];

    cx.update(|cx| {
        cx.set_global(swale::runtime::build().unwrap());
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
    });
    let window = cx.open_window(size(px(900.), px(800.)), |window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });

    // Writing: two different passphrases write nothing.
    let exported = connections.clone();
    in_window(window, cx, |window, cx| open_export(exported, window, cx));
    type_into(window, "backup-passphrase", PASSPHRASE, cx);
    type_into(window, "backup-passphrase-again", "something else entirely", cx);
    click(window, "export-connections", cx);
    assert!(is_on_screen(window, "export-error", cx) && !cx.did_prompt_for_new_path());
    type_into(window, "backup-passphrase-again", PASSPHRASE, cx);
    click(window, "export-connections", cx);
    let chosen = file.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    wait_until(cx, "the file", |cx| !is_on_screen(window, "export-connections", cx));
    assert!(!String::from_utf8_lossy(&fs::read(&file).unwrap()).contains("hunter2"));

    // Reading, where Shop has got another password since, and Lab is gone.
    let newer = Credentials { password: Some(secret("newer")), options: Vec::new() };
    secrets::save(&shop.connection, &newer).unwrap();
    secrets::delete(&lab.connection.id).unwrap();
    let taken = Rc::new(RefCell::new(Vec::new()));
    let (path, saved, keep) = (file.clone(), vec![shop.connection.clone()], taken.clone());
    in_window(window, cx, |window, cx| {
        let form = open_import(path, saved, window, cx);
        cx.subscribe(&form, move |_, TakenOver(connections), _| {
            keep.borrow_mut().extend(connections.clone())
        })
        .detach();
    });
    type_into(window, "import-passphrase", "a wrong passphrase", cx);
    click(window, "open-backup", cx);
    wait_until(cx, "the refusal", |cx| is_on_screen(window, "import-error", cx));
    type_into(window, "import-passphrase", PASSPHRASE, cx);
    click(window, "open-backup", cx);
    wait_until(cx, "the list", |cx| is_on_screen(window, "take-over-chosen", cx));
    click(window, "take-over-chosen", cx);
    wait_until(cx, "the import", |_| !taken.borrow().is_empty());
    let names: Vec<String> = taken.borrow().iter().map(|connection| connection.name.clone()).collect();
    assert_eq!(names, ["Lab"], "what is here already was replaced without a choice");
    assert_eq!(secrets::load(&shop.connection).unwrap(), newer);
    assert_eq!(secrets::load(&lab.connection).unwrap(), lab.credentials);
    assert_eq!(backup::effect_of(&shop, &connections), Effect::Replaces);

    #[cfg(target_os = "macos")]
    use_icloud(&connections, &lab, window, cx);
    fs::remove_dir_all(folder).unwrap();
}

#[cfg(target_os = "macos")]
fn use_icloud(connections: &[Connection], lab: &Entry, window: WindowHandle<Root>, cx: &mut TestAppContext) {
    // iCloud: the switch leaves production out, which goes only after its name was typed.
    let marks = Rc::new(RefCell::new(Vec::new()));
    let (keep, shown) = (marks.clone(), connections.to_vec());
    in_window(window, cx, |window, cx| {
        let view = open_icloud(shown, window, cx);
        cx.subscribe(&view, move |_, changed: &ICloudChanged, _| {
            keep.borrow_mut().push((changed.connection_id.clone(), changed.is_in_icloud));
        })
        .detach();
    });
    cx.run_until_parked();
    assert!(cloud::list().unwrap().is_empty(), "something went to iCloud by itself");
    let in_icloud =
        || -> Vec<String> { cloud::list().unwrap().into_iter().map(|copy| copy.connection.name).collect() };
    wait_until(cx, "the first look", |cx| {
        click(window, "keep-in-icloud", cx);
        in_icloud() == ["Lab"]
    });
    wait_until(cx, "the mark", |_| marks.borrow().len() == 1);
    click(window, ("in-icloud", 0_usize), cx);
    assert!(is_on_screen(window, "send-to-icloud", cx));
    type_into(window, "icloud-name", "Lab", cx);
    click(window, "send-to-icloud", cx);
    assert_eq!(in_icloud(), ["Lab"]);
    type_into(window, "icloud-name", "Shop", cx);
    click(window, "send-to-icloud", cx);
    wait_until(cx, "the mark of production", |_| marks.borrow().len() == 2);
    assert_eq!(in_icloud().len(), 2);

    // Turning it off keeps the copies or deletes them, as the person says.
    click(window, ("in-icloud", 0_usize), cx);
    assert_eq!(in_icloud().len(), 2, "deleted without a question");
    click(window, "delete-copies", cx);
    wait_until(cx, "the deletion", |_| in_icloud() == ["Lab"]);
    wait_until(cx, "the end of the work", |cx| {
        click(window, "keep-in-icloud", cx);
        is_on_screen(window, "keep-copies", cx)
    });
    click(window, "keep-copies", cx);
    assert_eq!(in_icloud(), ["Lab"]);
    assert_eq!(marks.borrow().last(), Some(&(lab.connection.id.clone(), false)));
    assert_eq!(secrets::load(&lab.connection).unwrap(), lab.credentials, "this Mac lost its own");
}

struct Empty;

impl gpui_kit::Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut gpui_kit::Context<Self>) -> impl gpui_kit::IntoElement {
        div()
    }
}
