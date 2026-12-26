//! Runs against a real Cassandra or ScyllaDB server that it may write to:
//! `SWALE_TEST_CASSANDRA=cassandra://cassandra:cassandra@127.0.0.1:59042 cargo test --test cassandra`

use std::collections::HashSet;

use swale::{
    db::{
        MAX_CELL_CHARS, PAGE_ROWS, Position, Row, Selection, Table,
        cassandra::Cassandra,
        cql::{Address, Connection},
    },
    guard::NeedsApproval,
};
use url::Url;

const FIXTURE: [&str; 6] = [
    "DROP KEYSPACE IF EXISTS \"Swale test\"",
    "CREATE KEYSPACE \"Swale test\" WITH replication = {'class': 'NetworkTopologyStrategy', 'replication_factor': 1}",
    "USE \"Swale test\"",
    "CREATE TYPE place (city text, floor int)",
    "CREATE TABLE \"Odd \"\"name\" (shop text, day date, n int, \"left\" text, total decimal, shared text static,
        PRIMARY KEY ((shop, day), n)) WITH CLUSTERING ORDER BY (n DESC)",
    "CREATE TABLE every_type (id uuid PRIMARY KEY, a_ascii ascii, a_bigint bigint, a_blob blob, a_boolean boolean,
        a_double double, a_duration duration, a_float float, a_inet inet, a_list list<text>, a_map map<text, int>,
        a_place frozen<place>, a_set set<int>, a_smallint smallint, a_time time, a_timestamp timestamp,
        a_tinyint tinyint, a_tuple tuple<int, text>, a_varint varint, a_vector vector<float, 3>, empty text)",
];

const EVERY_TYPE: &str = "INSERT INTO every_type JSON '{\"id\": \"5c56c793-69f3-4fbf-87e6-c4bf54c28c26\",
    \"a_ascii\": \"plain\", \"a_bigint\": -9007199254740993, \"a_blob\": \"0x00ff\", \"a_boolean\": true,
    \"a_double\": 1.5, \"a_duration\": \"1mo2d3h\", \"a_float\": -0.25, \"a_inet\": \"::1\",
    \"a_list\": [\"it''s\", \"b\"], \"a_map\": {\"k\": 1}, \"a_place\": {\"city\": \"Ağrı\", \"floor\": null},
    \"a_set\": [3, 1], \"a_smallint\": -2, \"a_time\": \"18:02:03.5\", \"a_timestamp\": \"2026-12-24 18:02:00.123+0000\",
    \"a_tinyint\": -1, \"a_tuple\": [1, \"x\"], \"a_varint\": 123456789012345678901234567890,
    \"a_vector\": [1, 2.5, -3]}'";

async fn read_all(server: &Cassandra, table: &Table, filter: &str) -> Vec<Row> {
    let selection = Selection { filter: filter.into(), ..Selection::default() };
    let mut rows = Vec::new();
    let mut position = Some(Position::Start);
    while let Some(current) = position {
        let page = server.page(table, &selection, &current).await.unwrap();
        assert!(page.rows.len() <= PAGE_ROWS);
        rows.extend(page.rows);
        position = page.next;
    }
    rows
}

async fn open(server: &Cassandra, name: &str) -> Table {
    let relations = server.relations().await.unwrap();
    server.open_table(relations.into_iter().find(|relation| relation.name == name).unwrap()).await.unwrap()
}

async fn fill(url: &Url) -> Connection {
    let address = Address { host: url.host_str().unwrap(), port: url.port().unwrap(), uses_tls: false };
    let login = url.password().map(|password| (url.username().to_owned(), password.to_owned()));
    let setup = Connection::open(address, login).await.unwrap();
    let run = async |statement: &str| {
        setup.query(statement, 1, None).await.unwrap_or_else(|error| panic!("{statement}: {error}"));
    };
    for statement in FIXTURE {
        run(statement).await;
    }
    run(EVERY_TYPE).await;
    for n in 0..450 {
        let note = if n == 0 { "ğ".repeat(2000) } else { format!("O''Brien {n}") };
        run(&format!(
            "INSERT INTO \"Odd \"\"name\" (shop, day, n, \"left\", total) VALUES ('s{}', '2026-12-24', {n}, '{note}', {n}.50)",
            n % 3
        ))
        .await;
    }
    setup
}

#[tokio::test]
async fn browses_every_row_once_and_never_writes() {
    let Ok(url) = std::env::var("SWALE_TEST_CASSANDRA") else {
        eprintln!("skipped: SWALE_TEST_CASSANDRA is not set");
        return;
    };
    let parsed = Url::parse(&url).unwrap();
    let setup = fill(&parsed).await;
    if parsed.password().is_some() {
        let error = Cassandra::connect(&url, Some("wrong-secret")).await.err().unwrap().to_string();
        assert!(error.contains("password") && !error.contains("wrong-secret"), "{error}");
    }

    let everywhere = Cassandra::connect(&url, None).await.unwrap();
    assert!(everywhere.databases().await.unwrap().contains(&"Swale test".to_owned()));
    assert!(
        everywhere.relations().await.unwrap().iter().all(|relation| !relation.schema.starts_with("system"))
    );
    assert!(Cassandra::connect(&format!("{url}/nope"), None).await.is_err());

    let server = Cassandra::connect(&format!("{url}/Swale%20test"), None).await.unwrap();
    assert_eq!(server.current_database().await.unwrap(), "Swale test");
    assert_eq!(server.relations().await.unwrap().len(), 2);
    let table = open(&server, "Odd \"name").await;
    let names: Vec<_> = table.columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(names, ["shop", "day", "n", "left", "shared", "total"]);
    let key: Vec<_> = table.key.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(key, ["shop", "day", "n"]);
    assert!(table.columns[2].is_numeric && table.columns[5].is_numeric && !table.columns[1].is_numeric);

    let rows = read_all(&server, &table, "").await;
    let distinct: HashSet<_> = rows.iter().map(|row| &row[2]).collect();
    assert_eq!((rows.len(), distinct.len()), (450, 450));
    let row = |n: &str| rows.iter().find(|row| row[2].as_deref() == Some(n)).unwrap();
    let texts: Vec<_> = row("7").iter().map(|cell| cell.as_deref().unwrap_or("NULL")).collect();
    assert_eq!(texts, ["s1", "2026-12-24", "7", "O'Brien 7", "NULL", "7.50"]);
    assert_eq!(row("0")[3].as_ref().unwrap().chars().count(), MAX_CELL_CHARS + 1);

    // The server explains a filter that needs ALLOW FILTERING, and accepts it with these words.
    assert_eq!(read_all(&server, &table, "shop = 's1' AND day = '2026-12-24' AND n < 10").await.len(), 3);
    let selection = Selection { filter: "n < 10".into(), ..Selection::default() };
    let error = server.page(&table, &selection, &Position::Start).await.unwrap_err().to_string();
    assert!(error.contains("ALLOW FILTERING"), "{error}");
    assert_eq!(read_all(&server, &table, "n < 10 ALLOW FILTERING").await.len(), 10);

    let every_type = open(&server, "every_type").await;
    let row = read_all(&server, &every_type, "").await.remove(0);
    let texts: Vec<_> = row.iter().map(|cell| cell.as_deref().unwrap_or("NULL")).collect();
    assert_eq!(
        texts,
        [
            "5c56c793-69f3-4fbf-87e6-c4bf54c28c26",
            "plain",
            "-9007199254740993",
            "0x00ff",
            "true",
            "1.5",
            "1mo2d10800000000000ns",
            "-0.25",
            "::1",
            "['it''s', 'b']",
            "{'k': 1}",
            "{city: 'Ağrı', floor: null}",
            "{1, 3}",
            "-2",
            "18:02:03.500000000",
            "2026-12-24 18:02:00.123+0000",
            "-1",
            "(1, 'x')",
            "123456789012345678901234567890",
            "[1.0, 2.5, -3.0]",
            "NULL",
        ]
    );

    // Typed statements only read.
    let result = server.run("SELECT n, total FROM \"Odd \"\"name\"", 300).await.unwrap();
    assert_eq!((result.rows.len(), result.is_cut, result.columns[1].is_numeric), (300, true, true));
    let result = server.run("-- all of them\nselect count(*) from \"Odd \"\"name\"", 5).await.unwrap();
    assert_eq!((result.rows, result.is_cut), (vec![vec![Some("450".to_owned())]], false));
    for refused in
        ["DROP TABLE every_type", "/* SELECT */ TRUNCATE every_type", "BEGIN BATCH APPLY BATCH", ""]
    {
        assert!(server.run(refused, 5).await.unwrap_err().is::<NeedsApproval>(), "{refused} was sent");
    }
    let error = server.run("SELECT * FROM nope", 5).await.unwrap_err().to_string();
    assert!(error.contains("nope"), "{error}");

    // An approved statement changes the row, and the whole value can be exported.
    #[cfg(feature = "driver")]
    {
        use std::sync::Arc;
        use swale::{db::Server, guard::Approval};
        let server = Arc::new(Server::connect(&format!("{url}/Swale%20test"), None).await.unwrap());
        let filter = "shop = 's0' AND day = '2026-12-24' AND n = 0";
        let statement = format!("UPDATE \"Odd \"\"name\" SET total = 9.25 WHERE {filter}");
        assert!(server.run(&statement, 1).await.unwrap_err().is::<NeedsApproval>());
        let approval = Approval::for_test(&server, &[statement], None);
        server.run_and_change(approval, 1).await.unwrap();
        let whole = Selection {
            filter: filter.into(),
            value_length: swale::db::ValueLength::Whole,
            ..Selection::default()
        };
        let row = server.page(&table, &whole, &Position::Start).await.unwrap().rows.remove(0);
        assert_eq!(row[5].as_deref(), Some("9.25"));
        assert_eq!(row[3].as_ref().unwrap().chars().count(), 2000);
        assert!(matches!(server.access(&table).await.unwrap(), swale::db::edit::Access::ReadOnly(_)));
    }

    // Cancelling a query leaves the connection usable.
    let selection = Selection::default();
    let (stopped, cancelled) =
        tokio::join!(biased; server.page(&table, &selection, &Position::Start), server.cancel());
    cancelled.unwrap();
    assert_eq!(stopped.unwrap_err().to_string(), "Cancelled");
    assert_eq!(read_all(&server, &every_type, "").await.len(), 1);

    // Eight rows of 9 MB do not fit in one answer.
    setup.query("CREATE TABLE large (n int PRIMARY KEY, body text)", 1, None).await.unwrap();
    for n in 0..8 {
        let insert = format!("INSERT INTO large (n, body) VALUES ({n}, '{}')", "x".repeat(9 * 1024 * 1024));
        setup.query(&insert, 1, None).await.unwrap();
    }
    let large = open(&server, "large").await;
    assert_eq!(read_all(&server, &large, "").await.len(), 8);
    assert!(!server.is_closed());
    setup.query("DROP KEYSPACE \"Swale test\"", 1, None).await.unwrap();
}
