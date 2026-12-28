//! Attacks the approval dialog and the approvals it gives: `cargo test --features driver --test guard_window`
#![cfg(feature = "driver")]

use std::{cell::RefCell, fs, path::PathBuf, rc::Rc, sync::Arc};

use gpui_kit::{
    AppContext as _, Context, IntoElement, Render, TestAppContext, Window, WindowHandle, base::Root, div, px,
    size, test::TestWindowExt as _,
};
use swale::{
    connections::{Connection, Environment},
    db::Server,
    guard::{Approval, Author, Change, Place, Undo},
    undo::{Outlook, Safeguard},
    view::approval,
};

struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// What the dialog gave out so far.
type Given = Rc<RefCell<Vec<Approval>>>;

/// Everything in this file happens in one test, because the folder of the log is set for the whole process.
fn use_own_data_folder() -> PathBuf {
    let folder = std::env::temp_dir().join(format!("swale-guard-window-{}", std::process::id()));
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    // SAFETY: this is the only test of the process, and nothing else reads the environment yet.
    unsafe { std::env::set_var("SWALE_DATA_DIR", &folder) };
    folder
}

async fn open_file(folder: &std::path::Path, name: &str) -> Arc<Server> {
    let file = folder.join(name);
    let database = rusqlite::Connection::open(&file).unwrap();
    database.execute_batch("create table orders (id integer primary key, note text)").unwrap();
    Arc::new(
        Server::connect(
            &swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(),
            None,
        )
        .await
        .unwrap(),
    )
}

fn place(environment: Option<Environment>) -> Place {
    let connection = Connection { environment, ..Connection::new("Shop".into(), "sqlite:///shop.db".into()) };
    Place::new(connection, String::new())
}

fn change(statement: &str) -> Change {
    Change {
        statements: vec![statement.to_owned()],
        rows: Some(1),
        table: Some("orders".into()),
        undo: Undo::RolledBack,
        author: Author::Client("Codex\u{202e}".into()),
        outlook: Outlook::kept(vec!["orders has triggers.".into()]),
        more: None,
    }
}

fn ask(
    window: WindowHandle<Root>,
    change: Change,
    server: &Arc<Server>,
    given: &Given,
    cx: &mut TestAppContext,
) {
    let (server, given) = (server.clone(), given.clone());
    in_window(window, cx, move |window, cx| {
        approval::ask(change, &server, window, cx, move |approval, _, _| given.borrow_mut().push(approval));
    });
}

fn in_window(
    window: WindowHandle<Root>,
    cx: &mut TestAppContext,
    action: impl FnOnce(&mut Window, &mut gpui_kit::App),
) {
    cx.update_window(window.into(), |_, window, cx| {
        window.render_frame(cx);
        action(window, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

fn is_on_screen(window: WindowHandle<Root>, id: &'static str, cx: &mut TestAppContext) -> bool {
    let mut is_found = false;
    in_window(window, cx, |window, _| is_found = window.try_find(id).is_some());
    is_found
}

#[gpui_kit::test]
async fn nothing_but_a_deliberate_press_gives_an_approval_and_it_counts_once(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let folder = use_own_data_folder();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (server, other) = runtime
        .block_on(async { (open_file(&folder, "shop.db").await, open_file(&folder, "other.db").await) });
    cx.update(|cx| {
        cx.set_global(swale::runtime::build().unwrap());
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
    });
    let window = cx.open_window(size(px(1000.), px(800.)), |window, cx| {
        let empty = cx.new(|_| Empty);
        Root::new(empty, window, cx)
    });
    let given = Given::default();
    let update = "update orders set note = 'secret note' where id = 1";

    // A server that nobody announced cannot be changed.
    ask(window, change(update), &server, &given, cx);
    assert!(!is_on_screen(window, "confirm-change", cx));

    let staging = place(Some(Environment::Staging));
    cx.update(|cx| approval::opened(&server, staging, cx));
    ask(window, change(update), &server, &given, cx);
    assert!(is_on_screen(window, "confirm-change", cx));
    // Enter lands on Cancel, which has the focus, and closes the dialog.
    in_window(window, cx, |window, cx| window.press("enter", cx));
    assert!(given.borrow().is_empty());
    assert!(!is_on_screen(window, "confirm-change", cx));

    // Enter on the button itself does nothing either.
    ask(window, change(update), &server, &given, cx);
    for keys in ["shift-tab", "enter", "tab", "enter"] {
        in_window(window, cx, |window, cx| window.press(keys, cx));
        assert!(given.borrow().is_empty(), "{keys} confirmed it");
    }
    if is_on_screen(window, "cancel-change", cx) {
        in_window(window, cx, |window, cx| window.click("cancel-change", cx));
    }

    // A press gives one approval, for this server only.
    ask(window, change(update), &server, &given, cx);
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    assert_eq!(given.borrow().len(), 1);
    let approval = given.borrow_mut().pop().unwrap();
    assert!(approval.redeem(&other).is_err());
    ask(window, change(update), &server, &given, cx);
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    let approved = given.borrow_mut().pop().unwrap().redeem(&server).unwrap();
    assert_eq!(approved.statements(), [update]);
    assert!(approved.covers(&[update.to_owned()]).is_ok());
    assert!(approved.covers(&[update.replace("id = 1", "id = 2")]).is_err());
    assert!(approved.covers(&[update.to_owned(), update.to_owned()]).is_err());
    approved.finish(&anyhow::Ok(()), Some(1));

    // A promise of an undo is never broken: without a record there is no permission to write.
    ask(window, change(update), &server, &given, cx);
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    let approved = given.borrow_mut().pop().unwrap().redeem(&server).unwrap();
    assert!(matches!(approved.safeguard(), Safeguard::Keep) && approved.loss_accepted().is_err());
    approved.finish(&anyhow::Ok(()), Some(1));

    // The list of changes knows it, without the value.
    let list = fs::read_to_string(folder.join("changes.jsonl")).unwrap();
    assert_eq!(list.lines().count(), 4, "{list}");
    assert!(list.contains("orders") && list.contains("\"done\"") && !list.contains("secret note"), "{list}");

    // What destroys needs the name of the table.
    ask(window, change("drop table orders"), &server, &given, cx);
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    in_window(window, cx, |window, cx| {
        window.click("destroyed-name", cx);
        window.input("order", cx);
    });
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    assert!(given.borrow().is_empty());
    in_window(window, cx, |window, cx| window.input("s", cx));
    in_window(window, cx, |window, cx| window.press("enter", cx));
    assert!(given.borrow().is_empty(), "Enter in the field confirmed it");
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    assert_eq!(given.borrow().len(), 1);
    given.borrow_mut().clear();

    // What cannot be undone is warned about twice, and always needs the name of the database, or here of the
    // connection, because SQLite has only one. The name of the table does not do.
    let for_good = || Change { outlook: Outlook::lost("orders has no primary key."), ..change(update) };
    ask(window, for_good(), &server, &given, cx);
    assert!(is_on_screen(window, "accept-loss", cx) && !is_on_screen(window, "confirm-change", cx));
    in_window(window, cx, |window, cx| window.press("enter", cx));
    assert!(!is_on_screen(window, "accept-loss", cx) && !is_on_screen(window, "confirm-change", cx));
    ask(window, for_good(), &server, &given, cx);
    for keys in ["shift-tab", "enter", "tab", "enter"] {
        in_window(window, cx, |window, cx| window.press(keys, cx));
        assert!(!is_on_screen(window, "confirm-change", cx), "{keys} went on");
    }
    if is_on_screen(window, "cancel-loss", cx) {
        in_window(window, cx, |window, cx| window.click("cancel-loss", cx));
    }
    ask(window, for_good(), &server, &given, cx);
    in_window(window, cx, |window, cx| window.click("accept-loss", cx));
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    in_window(window, cx, |window, cx| {
        window.click("destroyed-name", cx);
        window.input("orders", cx);
    });
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    assert!(given.borrow().is_empty());
    in_window(window, cx, |window, cx| {
        window.press("secondary-a", cx);
        window.input("Shop", cx);
    });
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    let approved = given.borrow_mut().pop().unwrap().redeem(&server).unwrap();
    assert!(approved.loss_accepted().is_ok());
    approved.finish(&anyhow::Ok(()), Some(1));

    // On production, what somebody else wrote needs the name of the connection, also when it only adds.
    let production = place(Some(Environment::Production));
    cx.update(|cx| approval::opened(&other, production, cx));
    let insert = "insert into orders values (9, 'new')";
    let proposed = Change { author: Author::Client("Codex".into()), ..change(insert) };
    ask(window, proposed, &other, &given, cx);
    if is_on_screen(window, "accept-loss", cx) {
        in_window(window, cx, |window, cx| window.click("accept-loss", cx));
    }
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    assert!(given.borrow().is_empty());
    in_window(window, cx, |window, cx| {
        window.click("destroyed-name", cx);
        window.input("Shop", cx);
    });
    in_window(window, cx, |window, cx| window.click("confirm-change", cx));
    assert_eq!(given.borrow_mut().drain(..).count(), 1);

    // On a development database the query of a person runs at once, but not what a client proposed. Nothing else skips
    // the review by that way.
    let client = || Change { author: Author::Client("Codex".into()), ..change(update) };
    let person = || Change { author: Author::Person, ..change("drop table orders") };
    for (environment, change, is_shown) in [
        (Some(Environment::Development), person(), false),
        (Some(Environment::Development), client(), true),
        (Some(Environment::Staging), person(), true),
        (Some(Environment::Production), person(), true),
        (None, person(), true),
    ] {
        let server = runtime.block_on(open_file(&folder, &format!("{environment:?} {is_shown}.db")));
        cx.update(|cx| approval::opened(&server, place(environment), cx));
        let taken = given.clone();
        in_window(window, cx, |window, cx| {
            approval::ask_unless_development(change, &server, window, cx, move |approval, _, _| {
                taken.borrow_mut().push(approval);
            });
        });
        assert_eq!(given.borrow_mut().drain(..).count(), usize::from(!is_shown), "{environment:?}");
        assert_eq!(is_on_screen(window, "confirm-change", cx), is_shown, "{environment:?}");
        if is_shown {
            in_window(window, cx, |window, cx| window.click("cancel-change", cx));
        }
    }

    // Windows keeps a file that is still open.
    _ = fs::remove_dir_all(folder);
}
