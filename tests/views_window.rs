//! Looks at each kind of database in the real window, without showing it. The first tests change nothing:
//! `cargo test --features driver --test views_window` with `SWALE_LOOK_REDIS`, `SWALE_LOOK_MONGODB` and
//! `SWALE_LOOK_QDRANT` set to servers with the sample data of the demo. Without them it is skipped.
//! The ones that save need `SWALE_TEST_REDIS` (it empties database 13) and `SWALE_TEST_MONGODB`.
#![cfg(feature = "driver")]

use std::time::{Duration, Instant};

use bson::{Document, doc};
use gpui_kit::{
    App, AppContext as _, ElementId, Role, TestAppContext, Window, WindowHandle,
    base::{
        Root,
        test_support::{snapshots, texts},
    },
    px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use swale::{
    connections::{Connection, ConnectionStore, Environment},
    secrets,
    view::Workspace,
};

struct Screen<'a> {
    window: WindowHandle<Root>,
    cx: &'a mut TestAppContext,
}

impl Screen<'_> {
    fn act(&mut self, action: impl FnOnce(&mut Window, &mut App)) {
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.render_frame(cx);
                action(window, cx);
            })
            .unwrap();
        self.cx.run_until_parked();
    }

    /// A line of the sidebar or of the tree of a view, by its name.
    fn click_line(&mut self, name: &str) {
        let start = format!("{name}, ");
        self.click_line_with(name, |label| label == name || label.starts_with(&start));
    }

    fn click_line_with(&mut self, awaited: &str, is_it: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let mut labels = Vec::new();
            self.act(|window, _| {
                let lines = window.find_all_by_role(Role::TreeItem);
                labels = lines.iter().filter_map(|line| line.label().map(str::to_owned)).collect();
            });
            if labels.iter().any(|label| is_it(label)) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no line {awaited:?}, only {labels:?} in\n{}",
                self.all_text()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        self.act(|window, cx| {
            let lines = window.find_all_by_role(Role::TreeItem);
            let line = lines.iter().rfind(|line| line.label().is_some_and(&is_it));
            let line = line.expect("the line is in a tree");
            let kind = if line.path().contains(&"outline".into()) { "outline-row" } else { "tree-row" };
            let Some(&ElementId::Integer(index)) = line.path().last() else {
                panic!("a line without a number")
            };
            window.click((kind, index as usize), cx);
        });
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        self.act(|window, cx| window.click(id, cx));
    }

    /// Replaces the value in the editor that is open, and saves after the review.
    fn write_and_save(&mut self, value: &str) {
        self.wait_for("Apply");
        self.press("secondary-a");
        self.act(|window, cx| window.input(value, cx));
        self.click("value-apply");
        self.wait_for("1 change, not saved");
        self.press("secondary-s");
        self.wait_for("Run change");
        self.click("confirm-change");
        self.wait_for("Saved 1 change");
    }

    fn press(&mut self, key: &str) {
        self.act(|window, cx| window.press(key, cx));
    }

    fn all_text(&mut self) -> String {
        let mut all = String::new();
        self.act(|window, _| {
            let shown = texts(window);
            let labels = snapshots(window);
            let labels = labels.iter().flat_map(|element| [element.label(), element.value()]).flatten();
            for text in shown.iter().map(|text| text.text()).chain(labels) {
                all.push_str(text);
                all.push('\n');
            }
        });
        all
    }

    fn shows(&mut self, wanted: &str) -> bool {
        self.all_text().contains(wanted)
    }

    fn wait_for(&mut self, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(40);
        while !self.shows(wanted) {
            assert!(Instant::now() < deadline, "no {wanted:?} on screen, only:\n{}", self.all_text());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// None without a server to look at.
fn open<'a>(server: &str, cx: &'a mut TestAppContext) -> Option<Screen<'a>> {
    let url = server_url(server)?;
    Some(open_url(server, &url, cx))
}

fn server_url(server: &str) -> Option<String> {
    let url = std::env::var(server).ok();
    if url.is_none() {
        eprintln!("skipped: {server} is not set");
    }
    url
}

/// `name` keeps the files of this test apart from the ones of the others.
fn open_url<'a>(name: &str, url: &str, cx: &'a mut TestAppContext) -> Screen<'a> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
    });
    secrets::keep_in_memory();
    let folder = std::env::temp_dir().join(format!("swale-look-{name}-{}", std::process::id()));
    static OWN_DATA: std::sync::Once = std::sync::Once::new();
    OWN_DATA.call_once(|| {
        let data = std::env::temp_dir().join(format!("swale-look-data-{}", std::process::id()));
        // Before any other thread of this program reads it.
        unsafe { std::env::set_var("SWALE_DATA_DIR", data) };
    });
    let store = ConnectionStore::in_folder(folder);
    let (url, credentials) = secrets::split_url(url).unwrap();
    let connection =
        Connection { environment: Some(Environment::Development), ..Connection::new("Test".into(), url) };
    secrets::save(&connection, &credentials).unwrap();
    store.save(&[connection]).unwrap();
    let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(store, window, cx));
        Root::new(workspace, window, cx)
    });
    Screen { window, cx }
}

#[gpui_kit::test]
async fn keys_stand_in_folders_and_open_by_their_type(cx: &mut TestAppContext) {
    let Some(mut screen) = open("SWALE_LOOK_REDIS", cx) else { return };
    screen.click_line("keys");
    screen.wait_for("customer:, 2 keys");
    screen.click_line("customer:1");
    screen.wait_for("Ada Kaya");
    assert!(screen.shows("3 fields") && screen.shows("Never expires"));
    screen.click_line("best:products");
    screen.wait_for("backpack");
    assert!(screen.shows("Read only"));
    screen.click_line("cart:17:expires");
    screen.wait_for("Expires in");

    screen.click("show-as-table");
    screen.wait_for("Show or hide columns");
}

#[gpui_kit::test]
async fn documents_open_as_a_tree(cx: &mut TestAppContext) {
    let Some(mut screen) = open("SWALE_LOOK_MONGODB", cx) else { return };
    screen.click_line("customers");
    // The first document is open, with its nested fields.
    screen.wait_for("Izmir");
    assert!(screen.shows("_id: ") && screen.shows("city: Izmir") && screen.shows("documents"));
    screen.click("show-as-table");
    screen.wait_for("Show or hide columns");
}

#[gpui_kit::test]
async fn points_show_their_payload(cx: &mut TestAppContext) {
    let Some(mut screen) = open("SWALE_LOOK_QDRANT", cx) else { return };
    screen.click_line("articles");
    screen.wait_for("title: Article 1");
    screen.wait_for("payload: 2 fields");
    assert!(screen.shows("points"));

    screen.act(|window, cx| {
        let buttons = window.find_all_by_role(Role::Button);
        let button = buttons.iter().find(|button| button.label() == Some("Find similar")).expect("a vector");
        let id = button.path().last().unwrap().clone();
        window.click(id, cx);
    });
    screen.wait_for("score");
    screen.click("close-similar");
    screen.wait_for("title: Article 1");
}

#[gpui_kit::test]
async fn a_changed_key_is_saved_after_its_review(cx: &mut TestAppContext) {
    let Some(url) = server_url("SWALE_TEST_REDIS") else { return };
    let url = format!("{}/13", url.trim_end_matches('/'));
    let mut setup = redis::Client::open(url.as_str()).unwrap().get_connection().unwrap();
    let mut fixture = redis::pipe();
    fixture.cmd("FLUSHDB").cmd("SET").arg("name").arg("old").cmd("SET").arg("other").arg("untouched");
    fixture.exec(&mut setup).unwrap();

    let mut screen = open_url("redis-save", &url, cx);
    screen.click_line("keys");
    screen.click_line("name");
    screen.wait_for("Never expires");
    screen.click("edit-key");
    screen.write_and_save("new ğ");
    screen.click("key-ttl");
    screen.write_and_save("5000");
    screen.wait_for("Expires in 1 h");

    let text = |setup: &mut redis::Connection, key: &str| -> String {
        redis::cmd("GET").arg(key).query(setup).unwrap()
    };
    assert_eq!((text(&mut setup, "name"), text(&mut setup, "other")), ("new ğ".into(), "untouched".into()));
    let seconds: i64 = redis::cmd("TTL").arg("name").query(&mut setup).unwrap();
    assert!((4_900..=5_000).contains(&seconds), "{seconds}");
    redis::cmd("FLUSHDB").exec(&mut setup).unwrap();
}

#[gpui_kit::test]
async fn a_changed_field_is_saved_after_its_review(cx: &mut TestAppContext) {
    let Some(url) = server_url("SWALE_TEST_MONGODB") else { return };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let database = runtime.block_on(async {
        let database = mongodb::Client::with_uri_str(&url).await.unwrap().database("swale_views");
        database.drop().await.unwrap();
        let people = [
            doc! { "_id": 1, "name": "Ada", "address": { "city": "Izmir" } },
            doc! { "_id": 2, "name": "Lena" },
        ];
        database.collection("people").insert_many(people).await.unwrap();
        database
    });
    let mut screen = open_url("mongodb-save", &format!("{url}/swale_views?authSource=admin"), cx);
    screen.click_line("people");
    screen.wait_for("name: Ada");
    screen.click_line("name");
    screen.press("enter");
    screen.write_and_save("Ayşe");
    screen.wait_for("name: Ayşe");
    assert!(screen.shows("city: Izmir"), "the document stays open");

    let people = database.collection::<Document>("people");
    let changed = runtime.block_on(async { people.find_one(doc! { "_id": 1 }).await }).unwrap().unwrap();
    assert_eq!(changed, doc! { "_id": 1, "name": "Ayşe", "address": { "city": "Izmir" } });
    runtime.block_on(async { database.drop().await }).unwrap();
}
