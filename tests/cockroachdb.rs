//! CockroachDB speaks the protocol of PostgreSQL. Runs against a real server that it may write to:
//! `SWALE_TEST_COCKROACHDB=cockroachdb://root@127.0.0.1:56257/defaultdb cargo test --test cockroachdb`

use std::{collections::HashSet, time::Duration};

use swale::{
    db::{PAGE_ROWS, Position, RelationKind, Row, Selection, Server, Sort, Table},
    schema::read_schema,
};
use tokio_postgres::NoTls;

const FIXTURE: &str = r#"
    CREATE SCHEMA swale_test;
    CREATE TABLE swale_test.orders (region STRING, number INT, total DECIMAL(10, 2), at TIMESTAMPTZ,
        details JSONB, ratio FLOAT, PRIMARY KEY (region, number));
    INSERT INTO swale_test.orders
        SELECT CASE WHEN n % 2 = 0 THEN 'east' ELSE 'O''west' END, n, n / 4, '2026-01-02 03:04:05.678+00',
               '{"a": [1, null]}', 0.1
        FROM generate_series(1, 450) AS n;
    CREATE TABLE swale_test.keyless (name STRING);
    INSERT INTO swale_test.keyless SELECT 'row ' || n::STRING FROM generate_series(1, 450) AS n;
    CREATE VIEW swale_test.big_orders AS SELECT number FROM swale_test.orders WHERE number > 440;
"#;

async fn connect() -> Option<Server> {
    let Ok(url) = std::env::var("SWALE_TEST_COCKROACHDB") else {
        eprintln!("skipped: SWALE_TEST_COCKROACHDB is not set");
        return None;
    };
    let (client, connection) =
        tokio_postgres::connect(&url.replace("cockroachdb://", "postgres://"), NoTls).await.unwrap();
    tokio::spawn(connection);
    client.batch_execute("DROP SCHEMA IF EXISTS swale_test CASCADE").await.unwrap();
    client.batch_execute(FIXTURE).await.unwrap();
    Some(Server::connect(&url, None).await.unwrap())
}

async fn open(server: &Server, name: &str) -> Table {
    let relations = server.relations().await.unwrap();
    let relation = relations.into_iter().find(|it| it.schema == "swale_test" && it.name == name).unwrap();
    server.open_table(relation).await.unwrap()
}

async fn every_row(server: &Server, table: &Table, selection: &Selection) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut position = Position::Start;
    loop {
        let page = server.page(table, selection, &position).await.unwrap();
        assert!(page.rows.len() <= PAGE_ROWS);
        rows.extend(page.rows);
        match page.next {
            Some(next) => position = next,
            None => return rows,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_postgres_driver_also_browses_cockroachdb() {
    let Some(server) = connect().await else { return };
    assert!(server.databases().await.unwrap().contains(&"defaultdb".to_owned()));
    let schema = read_schema(&server).await.unwrap();
    let schemas: HashSet<&str> = schema.tables.iter().map(|table| table.schema.as_str()).collect();
    assert_eq!(schemas, HashSet::from(["swale_test"]));

    let orders = open(&server, "orders").await;
    let names: Vec<&str> = orders.columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(names, ["region", "number", "total", "at", "details", "ratio"]);
    let key: Vec<&str> = orders.key.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(key, ["region", "number"]);
    let rows = every_row(&server, &orders, &Selection::default()).await;
    assert_eq!(rows.len(), 450);
    assert_eq!(rows.iter().collect::<HashSet<_>>().len(), 450);
    assert_eq!(rows[0][4].as_deref(), Some(r#"{"a": [1, null]}"#));

    let keyless = open(&server, "keyless").await;
    let rows = every_row(&server, &keyless, &Selection::default()).await;
    assert_eq!(rows.iter().collect::<HashSet<_>>().len(), 450);

    let view = open(&server, "big_orders").await;
    assert_eq!(view.relation.kind, RelationKind::View);
    let selection = Selection {
        filter: "number > 445".into(),
        sort: Some(Sort { column: "number".into(), descending: true }),
        ..Selection::default()
    };
    let rows = every_row(&server, &view, &selection).await;
    assert_eq!(rows.first(), Some(&vec![Some("450".to_owned())]));
    assert_eq!(rows.len(), 5);

    // Also without the guard, which reads the text before the server does.
    let Server::Postgres(driver) = &server else { panic!("CockroachDB has the driver of PostgreSQL") };
    for writing in ["DELETE FROM swale_test.orders", "CREATE TABLE swale_test.made (a INT)"] {
        let refused = driver.run(writing, 10).await.unwrap_err().to_string();
        assert!(refused.contains("read-only"), "{refused}");
    }
    assert_eq!(server.run("SELECT * FROM swale_test.orders", 10).await.unwrap().rows.len(), 10);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_statement_can_be_cancelled() {
    let Ok(url) = std::env::var("SWALE_TEST_COCKROACHDB") else { return };
    let server = Server::connect(&url, None).await.unwrap();
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        server.cancel().await.unwrap();
    };
    let both = async { tokio::join!(server.run("SELECT pg_sleep(20)", 1), cancel) };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), both).await.unwrap();
    assert!(outcome.unwrap_err().to_string().contains("canceled"));
    assert_eq!(server.run("SELECT 1", 1).await.unwrap().rows.len(), 1);
}
