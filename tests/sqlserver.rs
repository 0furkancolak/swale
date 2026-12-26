//! Runs against a real server that it may write to:
//! `SWALE_TEST_SQLSERVER='sqlserver://sa:<password>@127.0.0.1:51433/master' cargo test --test sqlserver`

use std::{collections::HashSet, time::Duration};

use swale::db::{MAX_CELL_CHARS, PAGE_ROWS, Position, RelationKind, Row, Selection, Server, Sort, Table};
use tiberius::{AuthMethod, Client, Config};
use tokio::net::TcpStream;
use tokio_util::compat::TokioAsyncWriteCompatExt as _;
use url::Url;

const DROP_FIXTURE: &str = "
    DROP VIEW IF EXISTS swale_test.big_orders;
    DROP TABLE IF EXISTS swale_test.orders, swale_test.keyless, swale_test.[odd ]] name];
    DROP SCHEMA IF EXISTS swale_test";

/// CREATE SCHEMA and CREATE VIEW each have to be alone.
const FIXTURE: [&str; 4] = [
    "CREATE SCHEMA swale_test",
    "WITH n AS (SELECT TOP 450 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS n FROM sys.all_columns)
     SELECT ISNULL(CASE WHEN n % 2 = 0 THEN N'east' ELSE N'O''west' END, N'') AS region,
            ISNULL(DATEADD(second, n, CONVERT(datetime, '2026-01-02T03:04:05.007')), 0) AS at,
            CONVERT(decimal(10, 2), n / 4.0) AS total, CASE WHEN n % 3 = 0 THEN n END AS maybe,
            REPLICATE(CONVERT(nvarchar(max), N'ğ'), 2000) AS note, CONVERT(varbinary(8), n) AS bytes,
            CONVERT(money, 1.2345) AS price, CONVERT(float, 0.1) AS ratio, NEWID() AS id
     INTO swale_test.orders FROM n;
     ALTER TABLE swale_test.orders ALTER COLUMN region nvarchar(20) NOT NULL;
     ALTER TABLE swale_test.orders ADD PRIMARY KEY (region, at);
     SELECT 'row ' + CONVERT(varchar(10), n) AS name INTO swale_test.keyless
     FROM (SELECT TOP 450 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) AS n FROM sys.all_columns) numbers",
    "CREATE TABLE swale_test.[odd ]] name] (place geography, day date, moment datetimeoffset(3), document xml);
     INSERT INTO swale_test.[odd ]] name]
        VALUES (geography::Point(41, 29, 4326), '2026-01-02', '2026-01-02T03:04:05.678+03:00', '<a/>')",
    "CREATE VIEW swale_test.big_orders AS SELECT total FROM swale_test.orders WHERE total > 110",
];

fn test_url() -> Option<String> {
    let url = std::env::var("SWALE_TEST_SQLSERVER").ok();
    if url.is_none() {
        eprintln!("skipped: SWALE_TEST_SQLSERVER is not set");
    }
    url
}

async fn write_fixture(url: &str) {
    let url = Url::parse(url).unwrap();
    let mut config = Config::new();
    let password = percent_decoded(url.password().unwrap());
    config.authentication(AuthMethod::sql_server(url.username(), password));
    config.trust_cert();
    let address = (url.host_str().unwrap(), url.port().unwrap_or(1433));
    let stream = TcpStream::connect(address).await.unwrap();
    let mut client = Client::connect(config, stream.compat_write()).await.unwrap();
    for statement in [DROP_FIXTURE].into_iter().chain(FIXTURE) {
        client.simple_query(statement).await.unwrap().into_results().await.unwrap();
    }
}

fn percent_decoded(text: &str) -> String {
    let form_value = format!("value={text}");
    url::form_urlencoded::parse(form_value.as_bytes()).next().unwrap().1.into_owned()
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

fn cells(row: &Row) -> Vec<&str> {
    row.iter().map(|cell| cell.as_deref().unwrap_or("NULL")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn browses_every_row_once_and_never_writes() {
    let Some(url) = test_url() else { return };
    write_fixture(&url).await;
    let server = Server::connect(&url, None).await.unwrap();
    assert!(server.databases().await.unwrap().contains(&server.current_database().await.unwrap()));

    let orders = open(&server, "orders").await;
    assert_eq!(orders.relation.estimated_rows, Some(450));
    assert_eq!(orders.key.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["region", "at"]);
    let rows = every_row(&server, &orders, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450));
    let first = cells(&rows[0]);
    assert_eq!(first[..4], ["east", "2026-01-02 03:04:07.007", "0.50", "NULL"]);
    assert_eq!(first[4].chars().count(), MAX_CELL_CHARS + 1);
    assert_eq!(first[5..8], ["0x0000000000000002", "1.2345", "0.1"]);

    let sorted = Selection {
        filter: "total > 10 -- a comment".into(),
        sort: Some(Sort { column: "maybe".into(), descending: false }),
        ..Selection::default()
    };
    let rows = every_row(&server, &orders, &sorted).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (410, 410));
    assert_eq!((rows[0][3].as_deref(), rows[409][3].as_deref()), (Some("42"), None));

    let keyless = open(&server, "keyless").await;
    let rows = every_row(&server, &keyless, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450));

    let odd = open(&server, "odd ] name").await;
    let rows = every_row(&server, &odd, &Selection::default()).await;
    let expected = ["POINT (29 41)", "2026-01-02", "2026-01-02 03:04:05.678 +03:00", "<a/>"];
    assert_eq!(cells(&rows[0]), expected);
    assert_eq!(open(&server, "big_orders").await.relation.kind, RelationKind::View);

    assert!(server.run("DELETE FROM swale_test.keyless", 10).await.is_err());
    let count = server.run("SELECT COUNT(*) AS n FROM swale_test.keyless", 10).await.unwrap();
    assert_eq!((count.columns[0].name.as_str(), cells(&count.rows[0])), ("n", vec!["450"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_statements_are_cut_and_can_be_cancelled() {
    let Some(url) = test_url() else { return };
    let server = Server::connect(&url, None).await.unwrap();
    let many = "SELECT a.object_id FROM sys.all_columns a CROSS JOIN sys.all_columns b";
    let result = server.run(many, 20).await.unwrap();
    assert_eq!((result.rows.len(), result.is_cut), (20, true));

    let types = "SELECT CONVERT(datetime2, '2026-01-02 03:04:05.1234567'), CONVERT(time, '03:04:05'),
        CONVERT(datetimeoffset, '2026-01-02 03:04:05 -03:30'), CONVERT(decimal(9, 3), -0.5), 0x0A, NULL";
    let expected = [
        "2026-01-02 03:04:05.1234567",
        "03:04:05.0000000",
        "2026-01-02 03:04:05.0000000 -03:30",
        "-0.500",
        "0x0A",
        "NULL",
    ];
    assert_eq!(cells(&server.run(types, 1).await.unwrap().rows[0]), expected);

    let cancel = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        server.cancel().await.unwrap();
    };
    let both = async { tokio::join!(server.run("SELECT 1; WAITFOR DELAY '00:00:20'", 1), cancel) };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), both).await.unwrap();
    assert_eq!(outcome.unwrap_err().to_string(), "The statement was cancelled");
    assert!(!server.is_closed());
    assert_eq!(cells(&server.run("SELECT 1", 1).await.unwrap().rows[0]), ["1"]);
}
