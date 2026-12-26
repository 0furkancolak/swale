//! Runs against a real MySQL or MariaDB server that it may write to:
//! `SWALE_TEST_MYSQL=mysql://root:test@127.0.0.1:53306 cargo test --test mysql`

use std::{collections::HashSet, time::Duration};

use mysql_async::{Conn, prelude::Queryable as _};
use swale::db::{
    MAX_CELL_CHARS, PAGE_ROWS, Position, Relation, RelationKind, Row, Selection, Sort, Table, mysql::MySql,
};

const FIXTURE: &str = r#"
    DROP DATABASE IF EXISTS swale_test;
    CREATE DATABASE swale_test CHARACTER SET utf8mb4;
    USE swale_test;
    CREATE TABLE numbers (n INT PRIMARY KEY);
    INSERT INTO numbers WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 450) SELECT n FROM s;
    CREATE TABLE `Odd ``"name` (
        region VARCHAR(40), `left` BIGINT, note TEXT, data JSON, raw_bytes BLOB, is_on BIT(1), place POINT,
        PRIMARY KEY (region, `left`)
    );
    INSERT INTO `Odd ``"name`
        SELECT CONCAT('O''Brien \\ ', n % 3), 9007199254740992 + n, IF(n % 2 = 0, REPEAT('ğ', 2000), NULL), '{"a": 1}',
               X'00FF', n % 2, POINT(1, 2)
        FROM numbers;
    CREATE TABLE by_bytes (id BINARY(2) PRIMARY KEY);
    INSERT INTO by_bytes SELECT UNHEX(LPAD(HEX(n * 97), 4, '0')) FROM numbers;
    CREATE TABLE by_enum (id ENUM('z', 'a'), n INT, PRIMARY KEY (id, n));
    INSERT INTO by_enum SELECT IF(n % 2, 'z', 'a'), n FROM numbers;
    CREATE TABLE keyless AS SELECT n AS value FROM numbers WHERE n <= 400;
    CREATE VIEW small AS SELECT 1.5 AS amount;
    CREATE FUNCTION add_row() RETURNS INT DETERMINISTIC MODIFIES SQL DATA
        BEGIN INSERT INTO swale_test.keyless VALUES (0); RETURN 1; END;
    CREATE VIEW writes_when_read AS SELECT add_row() AS value;
"#;

fn test_url() -> Option<String> {
    let url = std::env::var("SWALE_TEST_MYSQL").ok();
    if url.is_none() {
        eprintln!("skipped: SWALE_TEST_MYSQL is not set");
    }
    url
}

async fn read_all(server: &MySql, table: &Table, selection: &Selection) -> Vec<Row> {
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
    let mut setup = Conn::from_url(url.replace("mariadb://", "mysql://")).await.unwrap();
    setup.query_drop("SET GLOBAL log_bin_trust_function_creators = 1").await.unwrap();
    setup.query_drop(FIXTURE).await.unwrap();
    // Only MariaDB has this type.
    let mut resumed_tables = vec!["by_bytes", "by_enum"];
    if setup.query_drop("CREATE TABLE by_uuid (id UUID PRIMARY KEY)").await.is_ok() {
        setup.query_drop("INSERT INTO by_uuid SELECT UUID() FROM numbers").await.unwrap();
        resumed_tables.push("by_uuid");
    }
    // Backslashes in keys must survive a server that does not treat them as escapes.
    setup
        .query_drop("SET GLOBAL sql_mode = CONCAT(@@GLOBAL.sql_mode, ',NO_BACKSLASH_ESCAPES')")
        .await
        .unwrap();

    let server = MySql::connect(&url, None).await.unwrap();
    setup.query_drop("SET GLOBAL sql_mode = DEFAULT").await.unwrap();
    assert_eq!(server.current_database().await.unwrap(), "");
    let databases = server.databases().await.unwrap();
    assert!(databases.contains(&"swale_test".to_owned()) && !databases.contains(&"mysql".to_owned()));
    let relations = server.relations().await.unwrap();
    assert!(relations.iter().all(|relation| relation.schema != "mysql"));

    let keyed = server.open_table(find(&relations, "Odd `\"name")).await.unwrap();
    let rows = read_all(&server, &keyed, &Selection::default()).await;
    let distinct: HashSet<_> = rows.iter().map(|row| row[1].clone()).collect();
    assert_eq!((rows.len(), distinct.len()), (450, 450));
    let row = |wanted: &str| rows.iter().find(|row| row[1].as_deref() == Some(wanted)).unwrap();
    let odd_row = row("9007199254740993");
    assert_eq!(odd_row[2], None);
    assert_eq!(odd_row[3].as_deref(), Some(r#"{"a": 1}"#));
    assert_eq!((odd_row[4].as_deref(), odd_row[5].as_deref()), (Some("0x00ff"), Some("1")));
    assert!(odd_row[6].as_ref().unwrap().starts_with("0x"));
    assert_eq!(row("9007199254740994")[2].as_ref().unwrap().chars().count(), MAX_CELL_CHARS + 1);

    for name in resumed_tables {
        let table = server.open_table(find(&relations, name)).await.unwrap();
        let rows = read_all(&server, &table, &Selection::default()).await;
        assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450), "{name}");
    }

    let keyless = server.open_table(find(&relations, "keyless")).await.unwrap();
    let rows = read_all(&server, &keyless, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (400, 400));

    let view = server.open_table(find(&relations, "small")).await.unwrap();
    assert_eq!(view.relation.kind, RelationKind::View);
    assert!(view.columns[0].is_numeric);
    assert_eq!(read_all(&server, &view, &Selection::default()).await, vec![vec![Some("1.5".to_owned())]]);

    // Reading a view can run a function that writes. The session lets neither that nor a typed write through.
    let writing_view = server.open_table(find(&relations, "writes_when_read")).await;
    // MySQL refuses to read the view, and MariaDB does not even name its columns.
    if let Ok(writing_view) = writing_view {
        server.page(&writing_view, &Selection::default(), &Position::Start).await.unwrap_err();
    }
    for write in [
        "INSERT INTO swale_test.keyless VALUES (0)",
        "DROP TABLE swale_test.keyless",
        "CREATE TABLE swale_test.other (id INT)",
        "CREATE USER swale_other",
    ] {
        let error = server.run(write, 1).await.expect_err(write);
        assert!(error.to_string().contains("READ ONLY transaction"), "{write}: {error}");
    }
    assert_eq!(read_all(&server, &keyless, &Selection::default()).await.len(), 400);

    // A sorted and filtered table still gives every matching row once, although many share a value.
    let sort = |column: &str, descending| Some(Sort { column: column.into(), descending });
    let selection = Selection {
        filter: "`left` > 9007199254741002 -- a comment".into(),
        sort: sort("region", true),
        ..Selection::default()
    };
    let rows = read_all(&server, &keyed, &selection).await;
    assert_eq!(rows.iter().collect::<HashSet<_>>().len(), 440);
    assert!(rows.is_sorted_by(|one, next| one[0] >= next[0]));
    let rows = read_all(
        &server,
        &keyed,
        &Selection { filter: String::new(), sort: sort("note", false), ..Selection::default() },
    )
    .await;
    assert!(rows[0][2].is_some() && rows[449][2].is_none(), "NULL comes last");

    // Typed statements are cut at the limit, and a cancelled one leaves the connection usable.
    let cross_join = "SELECT a.n AS id, X'FF' AS raw FROM swale_test.numbers a, swale_test.numbers b, swale_test.numbers c";
    let result = server.run(cross_join, 20).await.unwrap();
    assert_eq!((result.columns[0].name.as_str(), result.rows.len(), result.is_cut), ("id", 20, true));
    assert_eq!(result.rows[0][1].as_deref(), Some("0xff"));
    let exact = server.run("SELECT 1; SELECT n FROM swale_test.numbers LIMIT 20", 20).await.unwrap();
    assert_eq!((exact.rows.len(), exact.is_cut), (20, false));
    let slow = "SELECT SUM(a.n + b.n + c.n * d.n) FROM swale_test.numbers a, swale_test.numbers b, swale_test.numbers c, swale_test.numbers d";
    let (stopped, cancelled) = tokio::join!(server.run(slow, 1), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        server.cancel().await
    });
    assert!(stopped.unwrap_err().to_string().contains("interrupted"));
    cancelled.unwrap();
    assert!(!server.is_closed());

    // A URL with a database lists only that one.
    let mut with_database = url::Url::parse(&url).unwrap();
    with_database.set_path("swale_test");
    let named = MySql::connect(with_database.as_str(), None).await.unwrap();
    assert_eq!(named.current_database().await.unwrap(), "swale_test");
    assert!(named.relations().await.unwrap().iter().all(|relation| relation.schema == "swale_test"));

    // A table dropped after it was listed says so instead of showing an empty grid.
    setup.query_drop("DROP TABLE swale_test.keyless").await.unwrap();
    let error = server.open_table(keyless.relation).await.unwrap_err();
    assert!(error.to_string().contains("no longer exists"), "{error}");

    // A broken connection is noticed, so the window can offer to connect again.
    let id = server.run("SELECT CONNECTION_ID()", 1).await.unwrap().rows[0][0].clone().unwrap();
    setup.query_drop(format!("KILL {id}")).await.unwrap();
    while server.current_database().await.is_ok() {}
    server.current_database().await.unwrap_err();
    assert!(server.is_closed());
}

#[tokio::test]
async fn says_what_the_server_said_when_it_refuses() {
    let Some(url) = test_url() else { return };
    let error = MySql::connect(&url, Some("wrong")).await.err().unwrap();
    assert!(error.to_string().contains("Access denied for user"), "{error}");

    // The test server signed its own certificate.
    let error = MySql::connect(&format!("{url}?ssl-mode=REQUIRED"), None).await.err().unwrap();
    assert!(error.to_string().to_lowercase().contains("certificate"), "{error}");
    MySql::connect(&format!("{url}?ssl-mode=DISABLED"), None).await.unwrap();
}
