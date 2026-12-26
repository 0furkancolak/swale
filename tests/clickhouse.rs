//! Runs against a real server that it may write to:
//! `SWALE_TEST_CLICKHOUSE=clickhouse://default:test@127.0.0.1:58123 cargo test --features driver --test clickhouse`
#![cfg(feature = "driver")]

use std::{collections::HashSet, sync::Arc, time::Duration};

use swale::{
    db::{
        MAX_CELL_CHARS, PAGE_ROWS, Position, Relation, RelationKind, Row, Selection, Server, Sort, Table,
        ValueLength, clickhouse::ClickHouse,
    },
    guard::Approval,
};
use url::Url;

/// `keyless` and `events` are written in two parts, and most rows of `events` share their sorting key.
const FIXTURE: [&str; 12] = [
    "DROP DATABASE IF EXISTS swale_test",
    "DROP USER IF EXISTS swale_reader",
    "CREATE DATABASE swale_test",
    r#"CREATE TABLE swale_test.`Odd \`"name` (
        region String, `le\\ft` UInt64, note Nullable(String), price Decimal(38, 20), tags Array(Int64),
        state AggregateFunction(sum, UInt64), only_on_insert UInt8 EPHEMERAL
    ) ENGINE = MergeTree ORDER BY (region, `le\\ft`)"#,
    r#"INSERT INTO swale_test.`Odd \`"name`
        SELECT concat('O\'Brien \\ ', toString(number % 3)), 9007199254740992 + number,
               if(number % 2 = 0, repeat('ğ', 2000), NULL), toDecimal128('1.00000000000000000001', 20),
               [number], initializeAggregation('sumState', number)
        FROM numbers(1, 450)"#,
    "CREATE TABLE swale_test.events (kind LowCardinality(String), n UInt32) ENGINE = MergeTree ORDER BY kind",
    "INSERT INTO swale_test.events SELECT 'click', number FROM numbers(300)",
    "INSERT INTO swale_test.events SELECT 'click', number FROM numbers(300, 300)",
    "CREATE TABLE swale_test.keyless (value UInt32) ENGINE = MergeTree ORDER BY tuple()",
    "INSERT INTO swale_test.keyless SELECT number FROM numbers(400)",
    "CREATE VIEW swale_test.small AS SELECT toDecimal32(1.5, 1) AS amount",
    "CREATE USER swale_reader IDENTIFIED BY 'reader' SETTINGS readonly = 1",
];

fn test_url() -> Option<String> {
    let url = std::env::var("SWALE_TEST_CLICKHOUSE").ok();
    if url.is_none() {
        eprintln!("skipped: SWALE_TEST_CLICKHOUSE is not set");
    }
    url
}

/// Changes the test server, which the engine under test refuses to do.
async fn write(url: &str, statement: &str) {
    let url = Url::parse(url).unwrap();
    let endpoint = format!("http://{}:{}/", url.host_str().unwrap(), url.port().unwrap());
    let request = reqwest::Client::new().post(endpoint).basic_auth(url.username(), url.password());
    let answer = request.body(statement.to_owned()).send().await.unwrap();
    let status = answer.status();
    assert!(status.is_success(), "{}", answer.text().await.unwrap());
}

async fn read_all(server: &ClickHouse, table: &Table, selection: &Selection) -> Vec<Row> {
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
    for statement in FIXTURE {
        write(&url, statement).await;
    }

    let server = ClickHouse::connect(&url, None).await.unwrap();
    assert_eq!(server.current_database().await.unwrap(), "default");
    let databases = server.databases().await.unwrap();
    assert!(databases.contains(&"swale_test".to_owned()) && !databases.contains(&"system".to_owned()));
    let relations = server.relations().await.unwrap();
    assert!(relations.iter().all(|relation| relation.schema != "system"));

    let odd = server.open_table(find(&relations, "Odd `\"name")).await.unwrap();
    assert_eq!((odd.columns.len(), odd.relation.estimated_rows), (6, Some(450)));
    let rows = read_all(&server, &odd, &Selection::default()).await;
    let distinct: HashSet<_> = rows.iter().map(|row| row[1].clone()).collect();
    assert_eq!((rows.len(), distinct.len()), (450, 450));
    assert!(rows.is_sorted_by(|one, next| one[0] <= next[0]));
    let row = |wanted: &str| rows.iter().find(|row| row[1].as_deref() == Some(wanted)).unwrap();
    let odd_row = row("9007199254740993");
    assert_eq!(odd_row[2], None);
    assert_eq!(odd_row[3].as_deref(), Some("1.00000000000000000001"));
    assert_eq!(odd_row[4].as_deref(), Some("[1]"));
    assert_eq!(row("9007199254740994")[2].as_ref().unwrap().chars().count(), MAX_CELL_CHARS + 1);

    for (name, count) in [("events", 600), ("keyless", 400)] {
        let table = server.open_table(find(&relations, name)).await.unwrap();
        let rows = read_all(&server, &table, &Selection::default()).await;
        assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (count, count), "{name}");
    }

    let view = server.open_table(find(&relations, "small")).await.unwrap();
    assert_eq!(view.relation.kind, RelationKind::View);
    assert!(view.columns[0].is_numeric);
    assert_eq!(read_all(&server, &view, &Selection::default()).await, vec![vec![Some("1.5".to_owned())]]);

    for statement in [
        "INSERT INTO swale_test.keyless VALUES (0)",
        "DROP TABLE swale_test.keyless",
        "CREATE TABLE swale_test.other (id UInt8) ENGINE = Memory",
        "SET readonly = 0",
        "SELECT 1 SETTINGS readonly = 0",
    ] {
        let error = server.run(statement, 1).await.expect_err(statement);
        assert!(error.to_string().contains("(READONLY)"), "{statement}: {error}");
    }
    let insert = "INSERT INTO swale_test.keyless VALUES (400), (401)";
    let changing = Arc::new(Server::ClickHouse(ClickHouse::connect(&url, None).await.unwrap()));
    let approval = Approval::for_test(&changing, &[insert.to_owned()], Some(2));
    assert_eq!(changing.run_and_change(approval, 1).await.unwrap().affected_rows, Some(2));
    server.run(insert, 1).await.unwrap_err();
    let count = server.run("SELECT count() FROM swale_test.keyless", 1).await.unwrap();
    assert_eq!(count.rows[0][0].as_deref(), Some("402"));
    let selection = Selection { value_length: ValueLength::Whole, ..Selection::default() };
    let rows = read_all(&server, &odd, &selection).await;
    assert_eq!(
        rows.iter().filter_map(|row| row[2].as_ref()).map(|note| note.chars().count()).max(),
        Some(2000)
    );

    // A sorted and filtered table still gives every matching row once, although many share a value.
    let events = server.open_table(find(&relations, "events")).await.unwrap();
    let sort = |column: &str, descending| Some(Sort { column: column.into(), descending });
    let selection =
        Selection { filter: "n >= 10 -- a comment".into(), sort: sort("kind", true), ..Selection::default() };
    let rows = read_all(&server, &events, &selection).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (590, 590));
    let selection = Selection { filter: String::new(), sort: sort("n", false), ..Selection::default() };
    let rows = read_all(&server, &events, &selection).await;
    let numbers: Vec<u32> = rows.iter().map(|row| row[1].as_ref().unwrap().parse().unwrap()).collect();
    assert!(numbers.into_iter().eq(0..600), "sorted as numbers, not as text");

    // Typed statements stop at the limit, long before the server could have produced every row.
    let endless =
        "SELECT number AS id, 1.5::Decimal(9, 2) AS price, 'a\nb' AS text, NULL AS nothing, nan AS odd
        FROM system.numbers";
    let result = server.run(endless, 20).await.unwrap();
    assert_eq!((result.columns[0].name.as_str(), result.rows.len(), result.is_cut), ("id", 20, true));
    assert_eq!((result.columns[0].data_type.as_str(), result.columns[2].is_numeric), ("UInt64", false));
    let last_row = [Some("19"), Some("1.5"), Some("a\nb"), None, Some("nan")];
    assert_eq!(result.rows[19].iter().map(Option::as_deref).collect::<Vec<_>>(), last_row);
    let exact = server.run("SELECT number FROM numbers(20);", 20).await.unwrap();
    assert_eq!((exact.rows.len(), exact.is_cut), (20, false));

    // An error is reported in the server's words, also when rows arrived before it.
    let error = server.run("SELECT nothing_here", 1).await.unwrap_err();
    assert!(error.to_string().starts_with("Unknown expression"), "{error}");
    let late_error = "concat(repeat('x', 100), toString(throwIf(number = 100000, 'too far')))";
    let fails_late = format!("SELECT {late_error} FROM numbers(200000) SETTINGS max_threads = 1");
    let error = server.run(&fails_late, usize::MAX).await.map(|result| result.rows.len()).unwrap_err();
    assert!(error.to_string().contains("too far"), "{error}");
    let error = server.run("SELECT 1 FORMAT Pretty", 1).await.unwrap_err();
    assert!(error.to_string().contains("FORMAT"), "{error}");

    // A cancelled statement leaves the server usable.
    let (stopped, cancelled) = tokio::join!(server.run("SELECT max(number) FROM system.numbers", 1), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        server.cancel().await
    });
    assert!(stopped.unwrap_err().to_string().contains("QUERY_WAS_CANCELLED"));
    cancelled.unwrap();
    server.databases().await.unwrap();

    // A login that is read only by itself may not change settings, and can still browse.
    let mut reader = Url::parse(&url).unwrap();
    reader.set_username("swale_reader").unwrap();
    reader.set_password(Some("reader")).unwrap();
    reader.set_path("swale_test");
    write(&url, "GRANT SELECT ON swale_test.* TO swale_reader").await;
    let reader = ClickHouse::connect(reader.as_str(), None).await.unwrap();
    assert_eq!(reader.current_database().await.unwrap(), "swale_test");
    assert!(reader.relations().await.unwrap().iter().all(|relation| relation.schema == "swale_test"));
    assert_eq!(read_all(&reader, &events, &Selection::default()).await.len(), 600);
    reader.run("INSERT INTO swale_test.keyless VALUES (0)", 1).await.unwrap_err();
    let fails_late = format!("SELECT 1, {late_error} FROM numbers(200000)");
    let error = reader.run(&fails_late, usize::MAX).await.map(|result| result.rows.len()).unwrap_err();
    assert!(error.to_string().contains("too far"), "{error}");

    // A table dropped after it was listed says so instead of showing an empty grid.
    write(&url, "DROP TABLE swale_test.events").await;
    let error = server.open_table(events.relation).await.unwrap_err();
    assert!(error.to_string().contains("no longer exists"), "{error}");
}

#[tokio::test]
async fn says_what_the_server_said_when_it_refuses() {
    let Some(url) = test_url() else { return };
    let error = ClickHouse::connect(&url, Some("wrong-secret")).await.err().unwrap();
    let error = format!("{error:?}");
    assert!(error.contains("Authentication failed") && !error.contains("wrong-secret"), "{error}");
    let error = ClickHouse::connect("clickhouse://127.0.0.1:1", None).await.err().unwrap();
    assert!(error.to_string().contains("refused"), "{error}");
}
