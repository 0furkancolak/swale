//! Products that share a driver with another engine. Each runs against a real server that it may write to:
//! `SWALE_TEST_TIMESCALEDB=timescaledb://postgres:test@127.0.0.1:55433/postgres cargo test --test compatible`,
//! and `SWALE_TEST_VALKEY` and `SWALE_TEST_DRAGONFLY` in the same way.

use std::collections::HashSet;

use swale::db::{Position, Row, Selection, Server, Sort, Table};

fn test_url(name: &str) -> Option<String> {
    let url = std::env::var(name).ok();
    if url.is_none() {
        eprintln!("skipped: {name} is not set");
    }
    url
}

async fn open(server: &Server, name: &str) -> Table {
    let relations = server.relations().await.unwrap();
    let relation = relations.into_iter().find(|relation| relation.name == name).unwrap();
    server.open_table(relation).await.unwrap()
}

async fn every_row(server: &Server, table: &Table, selection: &Selection) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut position = Position::Start;
    loop {
        let page = server.page(table, selection, &position).await.unwrap();
        rows.extend(page.rows);
        match page.next {
            Some(next) => position = next,
            None => return rows,
        }
    }
}

async fn reads_all_450_rows_once(server: &Server, name: &str) {
    let table = open(server, name).await;
    let by_name = Sort { column: "name".into(), descending: true };
    for sort in [None, Some(by_name)] {
        let rows = every_row(server, &table, &Selection { sort, ..Selection::default() }).await;
        assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_postgres_driver_browses_timescaledb() {
    let Some(url) = test_url("SWALE_TEST_TIMESCALEDB") else { return };
    let plain_url = url.replace("timescaledb://", "postgres://");
    let (setup, connection) = tokio_postgres::connect(&plain_url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(connection);
    let fixture = "
        DROP TABLE IF EXISTS measurements;
        CREATE TABLE measurements (at timestamptz NOT NULL, name text);
        SELECT create_hypertable('measurements', 'at', chunk_time_interval => interval '1 day');
        INSERT INTO measurements
            SELECT '2026-01-01'::timestamptz + n * interval '1 hour', 'row ' || n FROM generate_series(1, 450) n;";
    setup.batch_execute(fixture).await.unwrap();
    let server = Server::connect(&url, None).await.unwrap();
    reads_all_450_rows_once(&server, "measurements").await;
    // The pieces a table is stored in are not tables anyone made.
    let schemas: HashSet<String> =
        server.relations().await.unwrap().into_iter().map(|relation| relation.schema).collect();
    assert!(schemas.iter().all(|schema| !schema.starts_with("_timescaledb")), "{schemas:?}");
    // Without the guard, which reads the text before the server does.
    let Server::Postgres(driver) = &server else { panic!("TimescaleDB has the driver of PostgreSQL") };
    for writing in [
        "INSERT INTO measurements VALUES (now(), 'new')",
        "DELETE FROM measurements",
        "CREATE TABLE made (a int)",
        "SELECT drop_chunks('measurements', now() + interval '10 years')",
    ] {
        let refused = driver.run(writing, 10).await.expect_err(writing).to_string();
        assert!(refused.contains("read-only"), "{writing}: {refused}");
    }
    let count = setup.query_one("SELECT count(*) FROM measurements", &[]).await.unwrap();
    assert_eq!(count.get::<_, i64>(0), 450);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_redis_driver_browses_valkey_and_dragonfly() {
    for scheme in ["valkey", "dragonfly"] {
        let Some(url) = test_url(&format!("SWALE_TEST_{}", scheme.to_uppercase())) else { continue };
        let client = redis::Client::open(url.replace(scheme, "redis")).unwrap();
        let mut setup = client.get_multiplexed_async_connection().await.unwrap();
        let mut keys = redis::pipe();
        keys.cmd("FLUSHDB").ignore();
        for number in 0..450 {
            keys.cmd("SET").arg(format!("key {number}")).arg(number).ignore();
        }
        keys.cmd("HSET").arg("person").arg("name").arg("Ada").ignore();
        let _: () = keys.query_async(&mut setup).await.unwrap();

        let server = Server::connect(&url, None).await.unwrap();
        let relation = server.relations().await.unwrap().remove(0);
        let table = server.open_table(relation).await.unwrap();
        let rows = every_row(&server, &table, &Selection::default()).await;
        assert_eq!(rows.iter().collect::<HashSet<_>>().len(), 451, "{scheme}");
        server.run("GET \"key 7\"", 1).await.unwrap();
        server.run("DEL person", 1).await.unwrap_err();
        assert_eq!(every_row(&server, &table, &Selection::default()).await.len(), 451, "{scheme}");
    }
}
