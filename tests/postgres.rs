//! Runs against a real server that it may write to:
//! `SWALE_TEST_POSTGRES=postgres://postgres:test@localhost:55432/postgres cargo test`

use std::collections::HashSet;

use swale::db::{
    MAX_CELL_CHARS, PAGE_ROWS, Position, Relation, RelationKind, Selection, Sort, Table, postgres::Postgres,
};
use tokio_postgres::NoTls;

const FIXTURE: &str = r#"
    DROP SCHEMA IF EXISTS swale_test CASCADE;
    CREATE SCHEMA swale_test;
    SET search_path = swale_test;
    CREATE TABLE "Odd ""name" (region text, "left" int, note text, data jsonb, PRIMARY KEY (region, "left"));
    INSERT INTO "Odd ""name"
        SELECT E'O''Brien \\ ' || (n % 3), n, CASE WHEN n % 2 = 0 THEN repeat('ğ', 2000) END, '{"a": 1}'
        FROM generate_series(1, 450) n;
    CREATE TABLE keyless AS SELECT n AS value FROM generate_series(1, 400) n;
    CREATE VIEW small AS SELECT 1.5::numeric AS amount;
    CREATE FUNCTION add_row() RETURNS int LANGUAGE sql AS
        'INSERT INTO swale_test.keyless VALUES (0) RETURNING value';
    CREATE VIEW writes_when_read AS SELECT swale_test.add_row() AS value;
"#;

fn test_url() -> Option<String> {
    let url = std::env::var("SWALE_TEST_POSTGRES").ok();
    if url.is_none() {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
    }
    url
}

async fn read_all(server: &Postgres, table: &Table, selection: &Selection) -> Vec<Vec<Option<String>>> {
    let mut rows = Vec::new();
    let mut position = Some(Position::Start);
    while let Some(current) = position {
        let page = server.page(table, selection, &current).await.unwrap();
        assert!(page.rows.len() <= PAGE_ROWS);
        rows.extend(page.rows);
        position = page.next;
    }
    rows
}

fn find(relations: &[Relation], name: &str) -> Relation {
    let found = relations.iter().find(|relation| relation.schema == "swale_test" && relation.name == name);
    found.unwrap_or_else(|| panic!("{name} is not listed")).clone()
}

#[tokio::test]
async fn browses_every_row_once_and_never_writes() {
    let Some(url) = test_url() else { return };
    let (setup, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(connection);
    setup.batch_execute(FIXTURE).await.unwrap();

    let server = Postgres::connect(&url, None).await.unwrap();
    let relations = server.relations().await.unwrap();
    assert!(relations.iter().all(|relation| !relation.schema.starts_with("pg_")));

    let keyed = server.open_table(find(&relations, "Odd \"name")).await.unwrap();
    let rows = read_all(&server, &keyed, &Selection::default()).await;
    let distinct: HashSet<_> = rows.iter().map(|row| row[1].clone()).collect();
    assert_eq!((rows.len(), distinct.len()), (450, 450));
    let note = |wanted: &str| rows.iter().find(|row| row[1].as_deref() == Some(wanted)).unwrap()[2].clone();
    assert_eq!(note("1"), None);
    assert_eq!(note("2").unwrap().chars().count(), MAX_CELL_CHARS + 1);

    let keyless = server.open_table(find(&relations, "keyless")).await.unwrap();
    let rows = read_all(&server, &keyless, &Selection::default()).await;
    let distinct: HashSet<_> = rows.iter().collect();
    assert_eq!((rows.len(), distinct.len()), (400, 400));

    let view = server.open_table(find(&relations, "small")).await.unwrap();
    assert_eq!(view.relation.kind, RelationKind::View);
    assert!(view.columns[0].is_numeric);
    assert_eq!(read_all(&server, &view, &Selection::default()).await, vec![vec![Some("1.5".to_owned())]]);

    // Reading a view can run a function that writes. The session does not let it.
    let writing_view = server.open_table(find(&relations, "writes_when_read")).await.unwrap();
    let error = server.page(&writing_view, &Selection::default(), &Position::Start).await.unwrap_err();
    assert!(error.to_string().contains("read-only transaction"), "{error}");

    // A sorted and filtered table still gives every matching row once, although many share a value.
    let selection = Selection {
        filter: "\"left\" > 10 -- a comment".into(),
        sort: Some(Sort { column: "region".into(), descending: true }),
        ..Selection::default()
    };
    let rows = read_all(&server, &keyed, &selection).await;
    assert_eq!(rows.iter().collect::<HashSet<_>>().len(), 440);
    assert!(rows.is_sorted_by(|one, next| one[0] >= next[0]));

    // Typed statements are cut at the limit, and a cancelled one leaves the connection usable.
    let result = server.run("SELECT n AS id FROM generate_series(1, 50) n", 20).await.unwrap();
    assert_eq!((result.columns[0].name.as_str(), result.rows.len(), result.is_cut), ("id", 20, true));
    let (stopped, cancelled) = tokio::join!(server.run("SELECT pg_sleep(20)", 1), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        server.cancel().await
    });
    assert!(stopped.unwrap_err().to_string().contains("canceling statement"));
    cancelled.unwrap();
    assert!(server.databases().await.unwrap().contains(&server.current_database().await.unwrap()));

    // A table dropped after it was listed says so instead of showing an empty grid.
    setup.batch_execute("DROP TABLE swale_test.keyless").await.unwrap();
    let error = server.open_table(keyless.relation).await.unwrap_err();
    assert!(error.to_string().contains("no longer exists"), "{error}");
}

#[tokio::test]
async fn says_what_the_server_said_when_it_refuses() {
    let Some(url) = test_url() else { return };
    let error = Postgres::connect(&url, Some("wrong")).await.err().unwrap();
    assert!(error.to_string().contains("password authentication failed"), "{error}");
}

/// `SWALE_TEST_PGBOUNCER` is a pooler in transaction mode that shares one connection between all its clients.
#[tokio::test]
async fn leaves_no_settings_on_a_pooled_connection() {
    let Ok(url) = std::env::var("SWALE_TEST_PGBOUNCER") else {
        eprintln!("skipped: SWALE_TEST_PGBOUNCER is not set");
        return;
    };
    let (other_program, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(connection);
    other_program
        .batch_execute("DROP TABLE IF EXISTS pooled; CREATE TABLE pooled (id int PRIMARY KEY)")
        .await
        .unwrap();

    let server = Postgres::connect(&url, None).await.unwrap();
    for refused in ["INSERT INTO pooled VALUES (1)", "SELECT 1; INSERT INTO pooled VALUES (1)", "SELECT 1/0"]
    {
        server.run(refused, 1).await.unwrap_err();
    }
    let answer = server.run("SELECT 7 AS a; SELECT 8 AS b", 5).await.unwrap();
    assert_eq!((answer.columns[0].name.as_str(), &answer.rows), ("b", &vec![vec![Some("8".to_owned())]]));

    let settings = "SELECT current_setting('default_transaction_read_only') || ' '
        || current_setting('transaction_read_only') || ' ' || current_setting('statement_timeout')";
    let messages = other_program.simple_query(settings).await.unwrap();
    let row = messages.iter().find_map(|message| match message {
        tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0),
        _ => None,
    });
    assert_eq!(row, Some("off off 0"));
    other_program.batch_execute("INSERT INTO pooled VALUES (1)").await.unwrap();
}
