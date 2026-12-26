//! Drives the screens for administration and moving data, without showing them. It writes to
//! `SWALE_TEST_POSTGRES`: `cargo test --features driver --test admin_window`
#![cfg(feature = "driver")]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, ElementId, Render, TestAppContext, Window, WindowHandle,
    base::{
        Root,
        test_support::{snapshots, texts},
    },
    px, size,
    test::TestWindowExt as _,
};
use swale::{
    connections::{Connection, Environment},
    db::Server,
    guard::Place,
    view::{
        admin::{ManageView, Section, TableForm},
        approval,
        transfer::TransferView,
    },
};
use tokio::runtime::Runtime;

fn wait_on_screen(window: WindowHandle<Root>, id: impl Into<ElementId>, cx: &mut TestAppContext) {
    let id = id.into();
    wait_until(window, cx, |cx| is_on_screen(window, id.clone(), cx), &format!("{id:?}"));
}

fn wait_until(
    window: WindowHandle<Root>,
    cx: &mut TestAppContext,
    mut is_done: impl FnMut(&mut TestAppContext) -> bool,
    what: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !is_done(cx) {
        if Instant::now() > deadline {
            panic!("no {what}, only:\n{}", all_text(window, cx));
        }
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
}

fn all_text(window: WindowHandle<Root>, cx: &mut TestAppContext) -> String {
    let mut shown: Vec<String> = Vec::new();
    in_window(window, cx, |window, _| {
        shown = texts(window).iter().map(|text| text.text().to_owned()).collect();
        let elements = snapshots(window);
        shown.extend(elements.iter().filter_map(|element| Some(element.label()?.to_owned())));
    });
    shown.join("\n")
}

/// Drops and creates the schema.
fn open_server(schema: &str, runtime: &Runtime) -> Option<Arc<Server>> {
    let Ok(url) = std::env::var("SWALE_TEST_POSTGRES") else {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
        return None;
    };
    runtime.block_on(async {
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
        let running = tokio::spawn(connection);
        let fresh = format!("DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}");
        client.batch_execute(&fresh).await.unwrap();
        drop(client);
        running.await.unwrap().unwrap();
        Some(Arc::new(Server::connect(&url, None).await.unwrap()))
    })
}

fn open_window<View: Render>(
    server: &Arc<Server>,
    environment: Environment,
    cx: &mut TestAppContext,
    view: impl FnOnce(&mut Window, &mut gpui_kit::Context<View>) -> View,
) -> WindowHandle<Root> {
    cx.executor().allow_parking();
    swale::secrets::keep_in_memory();
    cx.update(|cx| {
        gpui_kit::init(cx);
        swale::theme::init(cx);
        swale::view::init(cx);
        cx.set_global(swale::runtime::build().unwrap());
        let connection =
            Connection { environment: Some(environment), ..Connection::new("shop".into(), String::new()) };
        approval::opened(server, Place::new(connection, "postgres".into()), cx);
    });
    cx.open_window(size(px(1200.), px(800.)), |window, cx| {
        let content = cx.new(|cx| view(window, cx));
        Root::new(content, window, cx)
    })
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

fn write(window: WindowHandle<Root>, id: impl Into<ElementId>, text: &str, cx: &mut TestAppContext) {
    in_window(window, cx, |window, cx| {
        window.click(id, cx);
        window.input(text, cx);
    });
}

fn value(runtime: &Runtime, server: &Server, query: &str) -> String {
    let result = runtime.block_on(server.run(query, 1)).unwrap();
    result.rows[0][0].clone().unwrap_or_default()
}

#[gpui_kit::test]
async fn a_table_is_made_only_after_the_review(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let Some(server) = open_server("swale_form_test", &runtime) else { return };
    let shown = server.clone();
    let window = open_window(&server, Environment::Development, cx, |window, cx| {
        let schema = "swale_form_test".to_owned();
        TableForm::new(shown, None, vec![schema.clone()], schema, window, cx)
    });
    wait_on_screen(window, "table-name", cx);
    write(window, "table-name", "orders", cx);
    click(window, "add-column", cx);
    write(window, ("column-name", 1_usize), "note", cx);
    write(window, ("column-type", 1_usize), "text", cx);
    click(window, "review-table", cx);
    // A new table loses nothing, so there is no warning before the review and no name to type.
    wait_on_screen(window, "confirm-change", cx);
    let count = "SELECT count(*) FROM information_schema.columns WHERE table_schema = 'swale_form_test'";
    assert_eq!(value(&runtime, &server, count), "0", "something ran before the approval");
    in_window(window, cx, |window, cx| window.press("enter", cx));
    assert_eq!(value(&runtime, &server, count), "0", "Enter approved it");
    // Enter pressed Cancel.
    click(window, "review-table", cx);
    wait_on_screen(window, "confirm-change", cx);
    assert!(!is_on_screen(window, "destroyed-name", cx), "a new table asked for a name");
    click(window, "confirm-change", cx);
    wait_until(window, cx, |_| value(&runtime, &server, count) == "2", "the new table");

    // The form now shows the table as it is, so a removed column is a change that destroys.
    // Only a new table can choose its schema.
    wait_until(window, cx, |cx| !is_on_screen(window, "table-schema", cx), "form of the saved table");
    wait_on_screen(window, ("remove-column", 1_usize), cx);
    click(window, ("remove-column", 1_usize), cx);
    click(window, "review-table", cx);
    // A dropped column can come back, so there is no warning, only the name.
    wait_on_screen(window, "confirm-change", cx);
    click(window, "confirm-change", cx);
    assert!(is_on_screen(window, "destroyed-name", cx), "it went on without the typed name");
    write(window, "destroyed-name", "orders", cx);
    click(window, "confirm-change", cx);
    wait_until(window, cx, |_| value(&runtime, &server, count) == "1", "the dropped column");
}

#[gpui_kit::test]
async fn every_part_of_the_manage_screen_opens(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let Some(server) = open_server("swale_manage_test", &runtime) else { return };
    let shown = server.clone();
    let mut manage = None;
    let window = open_window(&server, Environment::Production, cx, |window, cx| {
        manage = Some(cx.entity());
        ManageView::new(shown, window, cx)
    });
    let manage = manage.unwrap();
    let parts = [
        (Section::Objects, ("object-name", 0_usize).into()),
        (Section::Users, ("user-name", 0_usize).into()),
        (Section::Sizes, ElementId::from("Tables")),
        (Section::Extensions, ("extension-name", 0_usize).into()),
        (Section::Settings, ElementId::from("find-setting")),
    ];
    for (section, id) in parts {
        in_window(window, cx, |window, cx| manage.update(cx, |manage, cx| manage.open(section, window, cx)));
        wait_on_screen(window, id.clone(), cx);
    }
}

#[gpui_kit::test]
async fn an_import_into_production_is_kept_only_at_the_end(cx: &mut TestAppContext) {
    let runtime = Runtime::new().unwrap();
    let Some(server) = open_server("swale_import_test", &runtime) else { return };
    let file = std::env::temp_dir().join(format!("swale_import_test_{}.csv", std::process::id()));
    let table = file.file_stem().unwrap().to_str().unwrap().to_owned();
    std::fs::write(&file, "id,name\n1,Ada\n2,Grace\n").unwrap();
    let drop_old = format!("DROP TABLE IF EXISTS public.{table}");
    let (shown, mut transfer) = (server.clone(), None);
    let window = open_window(&server, Environment::Production, cx, |window, cx| {
        transfer = Some(cx.entity());
        TransferView::new(shown, Vec::new(), window, cx)
    });
    let transfer = transfer.unwrap();
    in_window(window, cx, |window, cx| {
        transfer.update(cx, |transfer, cx| transfer.open_file(file.clone(), window, cx));
    });
    wait_on_screen(window, "review-import", cx);
    let exists = format!("SELECT count(*) FROM pg_class WHERE relname = '{table}'");
    // The schema is known only when the tables were read, and until then there is nothing to review.
    wait_until(window, cx, |cx| !is_on_screen(window, "target-error", cx), "schemas to choose");
    click(window, "review-import", cx);
    wait_on_screen(window, "accept-loss", cx);
    click(window, "accept-loss", cx);
    write(window, "destroyed-name", "postgres", cx);
    click(window, "confirm-change", cx);
    assert!(is_on_screen(window, "confirm-change", cx), "production was written to without its name");
    write(window, "connection-name", "shop", cx);
    click(window, "confirm-change", cx);
    wait_on_screen(window, "keep-rows", cx);
    assert_eq!(value(&runtime, &server, &exists), "0", "it was kept before the decision");
    click(window, "keep-rows", cx);
    wait_until(window, cx, |_| value(&runtime, &server, &exists) == "1", "the table");
    assert_eq!(value(&runtime, &server, &format!("SELECT count(*) FROM public.{table}")), "2");
    runtime.block_on(async {
        let url = std::env::var("SWALE_TEST_POSTGRES").unwrap();
        let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(connection);
        client.batch_execute(&drop_old).await.unwrap();
    });
    std::fs::remove_file(file).unwrap();
}
