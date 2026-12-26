//! Values beside a statement, and plans, against real servers. Each part is skipped without its URL.

use swale::{
    db::{Engine, Server},
    workbench::{
        explain::{Measure, explain_statement, read_plan},
        params::prepare,
    },
};

async fn server(variable: &str) -> Option<Server> {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    Some(Server::connect(&url, None).await.unwrap())
}

/// The first row for a statement with named parameters.
async fn first_row(server: &Server, statement: &str, values: &[(&str, Option<&str>)]) -> Vec<Option<String>> {
    let prepared = prepare(statement, server.engine());
    let value_of = |name: &String| {
        let (_, value) = values.iter().find(|(known, _)| known == name).unwrap();
        value.map(str::to_owned)
    };
    let values: Vec<_> = prepared.names.iter().map(value_of).collect();
    let mut result = server.run_bound(&prepared.statement, &values, 10).await.unwrap();
    result.rows.remove(0)
}

fn row(cells: &[&str]) -> Vec<Option<String>> {
    cells.iter().map(|cell| Some((*cell).to_owned())).collect()
}

async fn check_plan(server: &Server, statement: &str, measure: Measure) {
    let statement = explain_statement(statement, server.engine(), measure).unwrap();
    let result = server.run(&statement, 1_000).await.unwrap();
    let lines: Vec<&str> = result.rows.iter().filter_map(|row| row[0].as_deref()).collect();
    let steps = read_plan(&lines.join("\n"), server.engine()).unwrap();
    assert_eq!(steps[0].milliseconds.is_some(), measure == Measure::Run);
    assert!(steps.iter().map(|step| step.share).sum::<f64>() > 0.99, "{steps:?}");
}

const INJECTION: &str = "x' OR 1=1; DROP TABLE a; --";

#[tokio::test]
async fn postgres_binds_values_and_explains() {
    let Some(server) = server("SWALE_TEST_POSTGRES").await else { return };
    let statement = "select n, n * 1.5 as n, date '2026-12-25', :text::text, :nothing::int is null
                     from generate_series(1, 20) n where n > :least order by 1 desc -- note";
    let values = [("text", Some(INJECTION)), ("nothing", None), ("least", Some("7"))];
    assert_eq!(
        first_row(&server, statement, &values).await,
        row(&["20", "30.0", "2026-12-25", INJECTION, "true"])
    );

    let many =
        server.run_bound("select g from generate_series(1, $1::int) g", &[Some("50".into())], 10).await;
    let many = many.unwrap();
    assert_eq!((many.rows.len(), many.is_cut), (10, true));
    let wrong = server.run_bound("select 1 where 1 = $1::int", &[Some("one".into())], 10).await;
    assert!(wrong.unwrap_err().to_string().contains("one"));
    let write = server.run_bound("create table swale_bound_test as select $1::text", &[None], 10).await;
    assert!(write.is_err(), "a session that only reads made a table");
    // The connection stays usable.
    assert_eq!(first_row(&server, "select :a", &[("a", Some("b"))]).await, row(&["b"]));

    let statement =
        "select count(*) from generate_series(1, 1000) a join generate_series(1, 1000) b on a = b";
    check_plan(&server, statement, Measure::Estimate).await;
    check_plan(&server, statement, Measure::Run).await;
}

#[tokio::test]
async fn mysql_binds_values_and_explains() {
    let Some(server) = server("SWALE_TEST_MYSQL").await else { return };
    let statement = "select n, n * 1.5, date('2026-12-25'), time('10:20:30'), :text, :nothing is null, 0x4142
                     from (select 1 n union all select 20) t where n > :least and n > :least limit 5";
    let values = [("text", Some(INJECTION)), ("nothing", None), ("least", Some("7"))];
    let expected = row(&["20", "30.0", "2026-12-25", "10:20:30", INJECTION, "1", "0x4142"]);
    assert_eq!(first_row(&server, statement, &values).await, expected);
    let write = server.run_bound("create table mysql.swale_bound_test (a int)", &[], 10).await;
    assert!(write.is_err(), "a session that only reads made a table");
    assert_eq!(first_row(&server, "select :a", &[("a", Some("b"))]).await, row(&["b"]));

    let statement = "select count(*) from mysql.user a join mysql.user b on a.user = b.user";
    check_plan(&server, statement, Measure::Estimate).await;
    check_plan(&server, statement, Measure::Run).await;
}

#[tokio::test]
async fn sqlite_binds_values() {
    let file = std::env::temp_dir().join(format!("swale-bound-{}.db", std::process::id()));
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch("create table a (n integer); insert into a values (1), (20)")
        .unwrap();
    let server = Server::connect(
        &swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(server.engine(), Engine::Sqlite);
    let values = [("text", Some(INJECTION)), ("nothing", None), ("least", Some("7"))];
    let statement = "select n, :text, :nothing is null from a where n > :least";
    assert_eq!(first_row(&server, statement, &values).await, row(&["20", INJECTION, "1"]));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_file(file);
}
