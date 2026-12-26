//! Runs against a real server that it may write to. It empties databases 14 and 15:
//! `SWALE_TEST_REDIS=redis://127.0.0.1:56379 cargo test --test redis -- --nocapture`

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use redis::{Client, aio::MultiplexedConnection, cmd, pipe};
use swale::db::{MAX_CELL_CHARS, Position, RelationKind, Row, Selection, Table, redis::Redis};

const SMALL_DATABASE: u8 = 15;
const LARGE_DATABASE: u8 = 14;
const MANY_KEYS: usize = 1_000_000;
/// `KEYS` held the server for 45 ms with this many keys, one `SCAN` step for less than 1 ms.
const SLOW_COMMAND: Duration = Duration::from_millis(30);

fn test_url(database: u8) -> Option<String> {
    let url = std::env::var("SWALE_TEST_REDIS").ok();
    if url.is_none() {
        eprintln!("skipped: SWALE_TEST_REDIS is not set");
    }
    url.map(|url| format!("{}/{database}", url.trim_end_matches('/')))
}

/// A second client, which prepares the data and watches the server.
async fn plain_connection(url: &str) -> MultiplexedConnection {
    let config = redis::AsyncConnectionConfig::new().set_response_timeout(Some(Duration::from_secs(60)));
    Client::open(url).unwrap().get_multiplexed_async_connection_with_config(&config).await.unwrap()
}

async fn open_keys(server: &Redis) -> Table {
    let keys = server.relations().await.unwrap().remove(0);
    server.open_table(keys).await.unwrap()
}

async fn read_all(server: &Redis, table: &Table, filter: &str) -> Vec<Row> {
    let selection = Selection { filter: filter.into(), ..Selection::default() };
    let mut rows = Vec::new();
    let mut position = Some(Position::Start);
    while let Some(current) = position {
        let page = server.page(table, &selection, &current).await.unwrap();
        rows.extend(page.rows);
        position = page.next;
    }
    rows
}

#[tokio::test]
async fn shows_every_kind_of_key_and_never_writes() {
    let Some(url) = test_url(SMALL_DATABASE) else { return };
    let mut setup = plain_connection(&url).await;
    let mut fixture = pipe();
    fixture.cmd("FLUSHDB");
    fixture.cmd("SET").arg("text").arg("Ayşe \"K\"").cmd("SET").arg("long").arg("ğ".repeat(3_000_000));
    fixture
        .cmd("SET")
        .arg(b"bin\xff\x00")
        .arg(b"\x01\xfeok")
        .cmd("SET")
        .arg("expiring")
        .arg(1)
        .arg("EX")
        .arg(1000);
    fixture.cmd("RPUSH").arg("list").arg((0..50).collect::<Vec<_>>());
    fixture.cmd("RPUSH").arg("huge list").arg("x".repeat(5_000_000));
    fixture.cmd("SADD").arg("set").arg("one");
    fixture.cmd("HSET").arg("hash").arg("name").arg("Ada");
    fixture.cmd("ZADD").arg("zset").arg(2.5).arg("second").arg(1).arg("first");
    fixture.cmd("XADD").arg("stream").arg("1-0").arg("city").arg("Ankara");
    for number in 0..1000 {
        fixture.cmd("SET").arg(format!("user:{number}")).arg(number);
    }
    fixture.exec_async(&mut setup).await.unwrap();

    let server = Redis::connect(&url, None).await.unwrap();
    assert_eq!(server.current_database().await.unwrap(), "15");
    assert_eq!(server.databases().await.unwrap().len(), 16);
    let relation = server.relations().await.unwrap().remove(0);
    assert_eq!((relation.kind, relation.estimated_rows), (RelationKind::Keys, Some(1010)));

    let table = open_keys(&server).await;
    let rows = read_all(&server, &table, "").await;
    assert_eq!(rows.len(), 1010);
    let row =
        |key: &str| rows.iter().find(|row| row[0].as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}"));
    let value = |key: &str| row(key)[4].clone().unwrap();
    assert_eq!(value("text"), "Ayşe \"K\"");
    assert_eq!(value("long"), "ğ".repeat(MAX_CELL_CHARS + 1));
    assert_eq!(value("bin\\xff\0"), "\u{1}\\xfeok");
    assert_eq!(value("list"), "0, 1, 2, 3, 4, 5, 6, 7, 8, 9, …");
    assert_eq!(value("huge list"), "1 items, too large to preview");
    assert_eq!(value("set"), "one");
    assert_eq!(value("hash"), "name: Ada");
    assert_eq!(value("zset"), "first: 1, second: 2.5");
    assert_eq!(value("stream"), "1-0 {city: Ankara}");
    assert_eq!((row("stream")[1].as_deref(), row("stream")[2].as_deref()), (Some("stream"), None));
    let seconds_left: u32 = row("expiring")[2].as_deref().unwrap().parse().unwrap();
    assert!((900..=1000).contains(&seconds_left));
    assert!(row("huge list")[3].as_deref().unwrap().parse::<u64>().unwrap() > 5_000_000);

    assert_eq!(read_all(&server, &table, "user:*").await.len(), 1000);
    assert_eq!(read_all(&server, &table, "user:99?").await.len(), 10);
    assert!(read_all(&server, &table, "nothing").await.is_empty());

    // Typed commands run only when the server calls them read-only.
    let result = server.run(r#"LRANGE "list" 0 -1"#, 20).await.unwrap();
    assert_eq!((result.rows.len(), result.is_cut), (20, true));
    let single = async |command| server.run(command, 5).await.unwrap().rows[0][0].clone();
    assert_eq!(single("get text").await.as_deref(), Some("Ayşe \"K\""));
    assert_eq!(single("GET missing").await, None);
    assert_eq!(single("OBJECT ENCODING hash").await.as_deref(), Some("listpack"));
    for refused in [
        "SET text changed",
        "FLUSHDB",
        "GETDEL text",
        "CONFIG GET databases",
        "SELECT 0",
        "SUBSCRIBE news",
        "BLPOP list 0",
        "XREAD BLOCK 0 STREAMS stream $",
        "EVAL_RO 'while true do end' 0",
        "KEYS *",
        "MULTI",
        "object|encoding hash",
    ] {
        assert!(server.run(refused, 5).await.is_err(), "{refused} was sent");
    }
    assert!(
        server.run("NOSUCH a", 5).await.unwrap_err().to_string().contains("does not know the command NOSUCH")
    );
    let error = server.run("GET hash", 5).await.unwrap_err();
    assert!(error.to_string().starts_with("WRONGTYPE Operation against"), "{error}");
    assert_eq!(single("GET text").await.as_deref(), Some("Ayşe \"K\""));
    assert!(!server.is_closed());

    // A server that hangs up is noticed.
    let clients: String = cmd("CLIENT").arg("LIST").query_async(&mut setup).await.unwrap();
    for client in clients.lines().filter(|client| client.contains(" db=15 ")) {
        let id = client.split_whitespace().next().unwrap().trim_start_matches("id=");
        // The server leaves out the connection that asks.
        cmd("CLIENT").arg("KILL").arg("ID").arg(id).exec_async(&mut setup).await.unwrap();
    }
    server.run("GET text", 5).await.unwrap_err();
    assert!(server.is_closed());
}

#[tokio::test(flavor = "multi_thread")]
async fn walking_a_million_keys_never_blocks_the_server() {
    let Some(url) = test_url(LARGE_DATABASE) else { return };
    let mut watcher = plain_connection(&url).await;
    fill(&mut watcher).await;
    pipe()
        .cmd("CONFIG")
        .arg("SET")
        .arg("slowlog-log-slower-than")
        .arg(SLOW_COMMAND.as_micros() as u64)
        .cmd("SLOWLOG")
        .arg("RESET")
        .exec_async(&mut watcher)
        .await
        .unwrap();

    let server = Redis::connect(&url, None).await.unwrap();
    let table = open_keys(&server).await;
    let walk = tokio::spawn(async move {
        let started = Instant::now();
        let mut keys = HashSet::new();
        for row in read_all(&server, &table, "").await {
            keys.insert(row[0].clone());
        }
        eprintln!("walked {} keys in {:?}", keys.len(), started.elapsed());
        let started = Instant::now();
        let selection = Selection { filter: "*:777777".into(), ..Selection::default() };
        let page = server.page(&table, &selection, &Position::Start).await.unwrap();
        eprintln!("first page of a rare filter took {:?}", started.elapsed());
        assert!(page.rows.len() <= 1 && started.elapsed() < Duration::from_secs(5));
        assert_eq!(read_all(&server, &table, "*:777777").await.len(), 1);

        // Cancelling ends the page at once and the connection goes on working.
        let selection = Selection { filter: "nothing".into(), ..Selection::default() };
        let (stopped, cancelled) = tokio::join!(server.page(&table, &selection, &Position::Start), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.cancel().await
        });
        cancelled.unwrap();
        assert_eq!(stopped.unwrap_err().to_string(), "Cancelled");
        assert_eq!(server.run("DBSIZE", 1).await.unwrap().rows, [[Some(MANY_KEYS.to_string())]]);
        keys.len()
    });

    let mut waits = Vec::new();
    while !walk.is_finished() {
        let asked = Instant::now();
        cmd("PING").exec_async(&mut watcher).await.unwrap();
        waits.push(asked.elapsed());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(walk.await.unwrap(), MANY_KEYS);
    waits.sort();
    let longest = waits[waits.len() - 1];
    let typical_worst = waits[waits.len() * 99 / 100];
    eprintln!("{} pings, 99% under {typical_worst:?}, longest {longest:?}", waits.len());
    assert!(typical_worst < Duration::from_millis(50) && longest < Duration::from_millis(250));
    let slow_commands: usize = cmd("SLOWLOG").arg("LEN").query_async(&mut watcher).await.unwrap();
    assert_eq!(slow_commands, 0, "a command held the server for more than {SLOW_COMMAND:?}");
    cmd("FLUSHDB").exec_async(&mut watcher).await.unwrap();
}

async fn fill(connection: &mut MultiplexedConnection) {
    cmd("FLUSHDB").exec_async(connection).await.unwrap();
    for start in (0..MANY_KEYS).step_by(10_000) {
        let pairs: Vec<_> =
            (start..start + 10_000).map(|number| (format!("item:{number}"), number)).collect();
        cmd("MSET").arg(pairs).exec_async(connection).await.unwrap();
    }
}
