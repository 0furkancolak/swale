//! Takes changes back on real databases. SQLite always runs, the servers when their address is given:
//! `SWALE_TEST_POSTGRES`, `SWALE_TEST_MYSQL`. The tests make and drop tables of their own that begin with `undo_`.
#![cfg(feature = "driver")]

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use swale::{
    db::{
        Engine, Page, Position, Selection, Server, Table,
        edit::{Change, NewCell, StoredRow, row_key},
    },
    guard::{Approval, Class, classify},
    secrets,
    undo::{
        CannotBeKept, Entry, Outlook, State, Store,
        back::Verdict,
        dropped::{Object, Renamed},
    },
};

fn folder() -> &'static PathBuf {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let folder = std::env::temp_dir().join(format!("swale-undo-test-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        secrets::keep_in_memory();
        // Before any other thread of this program reads it.
        unsafe { std::env::set_var("SWALE_DATA_DIR", folder.join("data")) };
        borrow_tools(&folder);
        folder
    })
}

/// One database, with the few words that differ between engines.
struct Bench {
    server: Arc<Server>,
    engine: Engine,
    /// For what other programs do to an SQLite file.
    file: Option<PathBuf>,
}

const TABLES: [&str; 4] = ["undo_marks", "undo_notes", "undo_orders", "undo_customers"];

impl Bench {
    async fn sqlite(name: &str) -> Self {
        let file = folder().join(format!("{name}.db"));
        rusqlite::Connection::open(&file).unwrap().execute_batch("PRAGMA user_version = 1").unwrap();
        let server = Server::connect(
            &swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(),
            None,
        )
        .await
        .unwrap();
        Self { server: Arc::new(server), engine: Engine::Sqlite, file: Some(file) }
    }

    async fn server(variable: &str, engine: Engine) -> Option<Self> {
        folder();
        let url = std::env::var(variable).ok()?;
        let server = Arc::new(Server::connect(&url, None).await.unwrap());
        Some(Self { server, engine, file: None })
    }

    /// Without a record, as somebody else would.
    async fn someone(&self, statement: &str) {
        if let Some(file) = &self.file {
            let connection = rusqlite::Connection::open(file).unwrap();
            // As in Swale, the tables of a file follow their foreign keys.
            connection.execute_batch(statement).unwrap_or_else(|error| panic!("{statement}: {error}"));
            return;
        }
        let approval = Approval::for_test(&self.server, &[statement.to_owned()], None);
        self.server
            .run_and_change(approval, 0)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error:#}"));
    }

    /// With an approval, because the guard refuses a function it does not know.
    async fn read(&self, query: &str) -> Vec<swale::db::Row> {
        let approval = Approval::for_test(&self.server, &[query.to_owned()], None);
        self.server.run_and_change(approval, 100).await.unwrap().result.rows
    }

    async fn change(&self, statement: &str) -> Result<String> {
        let approval = Approval::for_test_with_undo(&self.server, &[statement.to_owned()], None);
        self.server.run_and_change(approval, 0).await?;
        Ok(self.newest().id)
    }

    fn entries(&self) -> Vec<Entry> {
        let own = format!("test-{}", self.engine.label());
        let entries = Store::open_default().unwrap().entries().unwrap().into_iter();
        entries.filter(|entry| entry.connection_id == own).collect()
    }

    fn newest(&self) -> Entry {
        self.entries().remove(0)
    }

    async fn table(&self, name: &str) -> Table {
        let relations = self.server.relations().await.unwrap();
        let relation = relations.into_iter().find(|relation| relation.name == name).unwrap();
        self.server.open_table(relation).await.unwrap()
    }

    async fn rows(&self, name: &str) -> Page {
        let table = self.table(name).await;
        self.server.page(&table, &Selection::default(), &Position::Start).await.unwrap()
    }

    /// Everything that is stored, as the server itself writes it.
    async fn state(&self) -> Vec<Vec<Vec<Option<String>>>> {
        let mut state = Vec::new();
        for table in TABLES {
            let everything = format!("SELECT * FROM {table}");
            let mut rows = self.server.run(&everything, 100_000).await.unwrap().rows;
            rows.sort();
            state.push(rows);
        }
        state
    }

    async fn undo(&self, id: &str) -> Result<Verdict> {
        let (verdict, way) = self.server.look_back(id).await?;
        if let Some((way, preview)) = way {
            // Old values that go back into their rows are no reason to ask for a name.
            let is_plain = |shown: &str| shown.starts_with("UPDATE") && !shown.contains(" = CASE WHEN ");
            for statement in preview.shown.iter().filter(|shown| is_plain(shown)) {
                assert_eq!(classify(self.engine, statement), Class::Changes, "{statement}");
            }
            let approval = Approval::for_test_with_undo(&self.server, &preview.shown, preview.more());
            self.server.go_back(&way, &preview, approval).await?;
        }
        Ok(verdict)
    }

    async fn set_up(&self) {
        for table in TABLES {
            self.someone(&format!("DROP TABLE IF EXISTS {table}")).await;
        }
        let (bytes, real, moment, options) = match self.engine {
            Engine::MySql => ("BLOB", "FLOAT", "TIMESTAMP(3) NULL", " ENGINE=InnoDB"),
            Engine::Sqlite => ("BLOB", "REAL", "TEXT", ""),
            _ => ("BYTEA", "REAL", "TIMESTAMPTZ", ""),
        };
        self.someone(&format!(
            "CREATE TABLE undo_customers (id INTEGER PRIMARY KEY, name VARCHAR(100) NOT NULL, note TEXT){options}"
        ))
        .await;
        self.someone(&format!(
            "CREATE TABLE undo_orders (region VARCHAR(10) NOT NULL, id INTEGER NOT NULL, customer INTEGER,
                total DECIMAL(20,4), weight {real}, photo {bytes}, ordered {moment},
                PRIMARY KEY (region, id),
                FOREIGN KEY (customer) REFERENCES undo_customers (id) ON DELETE CASCADE){options}"
        ))
        .await;
        self.someone(&format!(
            "CREATE TABLE undo_notes (id INTEGER PRIMARY KEY, region VARCHAR(10), order_id INTEGER, note TEXT,
                FOREIGN KEY (region, order_id) REFERENCES undo_orders (region, id) ON DELETE SET NULL){options}"
        ))
        .await;
        self.someone(&format!("CREATE TABLE undo_marks (note TEXT){options}")).await;
        self.someone(
            "INSERT INTO undo_customers VALUES (1, 'Ayşe \"A\" O''Brien', NULL), (2, 'line\nbreak', ''),
                (3, 'back\\\\slash', 'x')",
        )
        .await;
        let (first, second) = match self.engine {
            Engine::Postgres => ("'\\x00ff'", "'2026-10-25 02:30:00.123+02'"),
            _ => ("X'00FF'", "'2026-10-24 02:30:00.123'"),
        };
        self.someone(&format!(
            "INSERT INTO undo_orders VALUES ('eu', 1, 1, 1234567890123456.7891, 0.1, {first}, {second}),
                ('eu', 2, 1, NULL, NULL, NULL, NULL), ('us', 1, 2, -0.5, 1e30, {first}, {second}),
                ('us', 2, 3, 0, 16777217, NULL, {second})"
        ))
        .await;
        self.someone(
            "INSERT INTO undo_notes VALUES (1, 'eu', 1, 'a'), (2, 'eu', 2, NULL), (3, 'us', 1, 'c'),
                (4, NULL, NULL, 'd')",
        )
        .await;
    }
}

async fn rows_come_back(bench: &Bench) {
    bench.set_up().await;
    let start = bench.state().await;

    for statement in [
        "UPDATE undo_orders SET total = total + 1, weight = 0.3, photo = NULL WHERE region = 'eu'",
        "UPDATE undo_customers SET note = 'same for all'",
        // Takes orders along and empties notes.
        "DELETE FROM undo_customers WHERE id = 1 OR undo_customers.name LIKE 'line%'",
        "DELETE FROM undo_customers;",
        "DELETE FROM undo_orders WHERE region IN ('eu', 'us') -- all of them",
        "UPDATE undo_customers SET note = note WHERE id = 1",
    ] {
        match bench.server.outlook_of_statement(statement).await {
            Outlook::CanBeUndone { .. } => {}
            Outlook::CannotBeUndone(loss) => panic!("{statement}: {loss:?}"),
        }
        let id = bench.change(statement).await.unwrap_or_else(|error| panic!("{statement}: {error:#}"));
        assert_eq!(bench.newest().state, State::Done);
        let changed = bench.state().await;
        let verdict = bench.undo(&id).await.unwrap_or_else(|error| panic!("{statement}: {error:#}"));
        assert_eq!(verdict, Verdict::Whole, "{statement}");
        assert_eq!(bench.state().await, start, "{statement}");
        // An undo can be undone too.
        let undo = bench.newest();
        assert_eq!(undo.undoes, [id]);
        assert_eq!(bench.undo(&undo.id).await.unwrap(), Verdict::Whole, "{statement}");
        assert_eq!(bench.state().await, changed, "{statement}");
        bench.undo(&bench.newest().id).await.unwrap();
        assert_eq!(bench.state().await, start, "{statement}");
    }
}

/// PostgreSQL only: what the text of a statement does not show.
async fn triggers_and_operators_cannot_hide_rows(bench: &Bench) {
    if bench.engine != Engine::Postgres {
        return;
    }
    bench.set_up().await;
    let before = bench.state().await;
    let skip = "CREATE OR REPLACE FUNCTION undo_skip() RETURNS trigger LANGUAGE plpgsql AS
                'BEGIN IF OLD.id = 1 THEN RETURN NULL; END IF; RETURN NEW; END'";
    bench.someone(skip).await;
    bench
        .someone(
            "CREATE TRIGGER skips BEFORE UPDATE ON undo_customers FOR EACH ROW EXECUTE FUNCTION undo_skip()",
        )
        .await;
    let error = bench.change("UPDATE undo_customers SET note = 'new'").await.unwrap_err();
    assert!(error.is::<CannotBeKept>(), "{error:#}");
    assert_eq!(bench.state().await, before);

    bench
        .someone(
            "CREATE FUNCTION undo_same(integer, integer) RETURNS boolean LANGUAGE sql AS 'SELECT $1 = $2'",
        )
        .await;
    bench.someone("CREATE OPERATOR === (LEFTARG = integer, RIGHTARG = integer, FUNCTION = undo_same)").await;
    let outlook = bench.server.outlook_of_statement("DELETE FROM undo_notes WHERE id === 1").await;
    bench.someone("DROP OPERATOR === (integer, integer)").await;
    bench.someone("DROP FUNCTION undo_same").await;
    bench.someone("DROP FUNCTION undo_skip CASCADE").await;
    assert!(matches!(outlook, Outlook::CannotBeUndone(_)), "{outlook:?}");
}

async fn a_dropped_column_comes_back(bench: &Bench) {
    if bench.engine == Engine::MySql {
        let outlook = bench.server.outlook_of_statement("ALTER TABLE undo_orders DROP COLUMN total").await;
        assert!(matches!(outlook, Outlook::CannotBeUndone(_)), "{outlook:?}");
        return;
    }
    bench.set_up().await;
    let is_postgres = bench.engine == Engine::Postgres;
    if is_postgres {
        for statement in [
            "ALTER TABLE undo_orders ALTER total SET DEFAULT 5, ADD CONSTRAINT total_fits CHECK (total < 1e17)",
            "CREATE INDEX undo_total ON undo_orders (total DESC) WHERE weight > 0",
            "COMMENT ON COLUMN undo_orders.total IS 'What it \\ cost''s'",
        ] {
            bench.someone(statement).await;
        }
    }
    const VALUES: &str =
        "SELECT region, id, customer, total, weight, photo FROM undo_orders ORDER BY region, id";
    const RULES: &str = "SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = 'undo_orders'::regclass
        UNION ALL SELECT conname || pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 'undo_orders'::regclass
        UNION ALL SELECT concat(attname, attnotnull, format_type(atttypid, atttypmod), pg_get_expr(adbin, adrelid),
            col_description(attrelid, attnum)) FROM pg_attribute LEFT JOIN pg_attrdef ON adrelid = attrelid AND adnum = attnum
            WHERE attrelid = 'undo_orders'::regclass AND attnum > 0 AND NOT attisdropped
        ORDER BY 1";
    let values = async || bench.server.run(VALUES, 100).await.unwrap().rows;
    let rules = async || match is_postgres {
        true => bench.server.run(RULES, 100).await.unwrap().rows,
        false => Vec::new(),
    };
    let start = (values().await, rules().await);

    const DROP: &str = "ALTER TABLE undo_orders DROP COLUMN total";
    let outlook = bench.server.outlook_of_statement(DROP).await;
    assert!(matches!(outlook, Outlook::CanBeUndone { .. }), "{outlook:?}");
    let id = bench.change(DROP).await.unwrap();
    assert!(bench.server.run(VALUES, 100).await.is_err());
    assert_eq!(bench.undo(&id).await.unwrap(), Verdict::Whole);
    assert_eq!((values().await, rules().await), start);

    // Away again by undoing the undo, and back once more, with a row gone in between.
    bench.undo(&bench.newest().id).await.unwrap();
    assert!(bench.server.run(VALUES, 100).await.is_err());
    bench.someone("DELETE FROM undo_orders WHERE region = 'us' AND id = 2").await;
    bench.undo(&bench.newest().id).await.unwrap();
    assert_eq!(values().await, start.0[..3]);

    // The key, and what somebody made again meanwhile.
    let outlook = bench.server.outlook_of_statement("ALTER TABLE undo_orders DROP COLUMN region").await;
    assert!(matches!(outlook, Outlook::CannotBeUndone(_)), "{outlook:?}");
    let id = bench.change(DROP).await.unwrap();
    bench.someone("ALTER TABLE undo_orders ADD COLUMN total TEXT").await;
    assert!(matches!(bench.undo(&id).await.unwrap(), Verdict::No(_)));
}

const DROPPED_ROWS: &str = "SELECT * FROM undo_dropped ORDER BY id";
const DROP_TABLE: &str = "DROP TABLE undo_dropped";

/// Everything about the table that is not a value.
fn rules_of(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => {
            "SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = 'undo_dropped'::regclass
             UNION ALL SELECT conname || pg_get_constraintdef(oid) FROM pg_constraint
                WHERE conrelid = 'undo_dropped'::regclass
             UNION ALL SELECT pg_get_triggerdef(oid) FROM pg_trigger
                WHERE tgrelid = 'undo_dropped'::regclass AND NOT tgisinternal
             UNION ALL SELECT concat(relacl, relowner::regrole) FROM pg_class WHERE oid = 'undo_dropped'::regclass
             UNION ALL SELECT concat(last_value) FROM undo_dropped_id_seq
             UNION ALL SELECT concat(attname, attnotnull, format_type(atttypid, atttypmod),
                pg_get_expr(adbin, adrelid), col_description(attrelid, attnum)) FROM pg_attribute
                LEFT JOIN pg_attrdef ON adrelid = attrelid AND adnum = attnum
                WHERE attrelid = 'undo_dropped'::regclass AND attnum > 0
             ORDER BY 1"
        }
        Engine::MySql => "SHOW CREATE TABLE undo_dropped",
        _ => "SELECT sql FROM sqlite_schema WHERE tbl_name = 'undo_dropped' ORDER BY rowid",
    }
}

async fn a_dropped_table_comes_back(bench: &Bench) {
    // Away first, so what is made below is known.
    bench.someone("DROP TABLE IF EXISTS undo_dropped").await;
    let statements: &[&str] = match bench.engine {
        Engine::Postgres => &[
            "CREATE TABLE undo_dropped (id SERIAL PRIMARY KEY, note TEXT COLLATE \"C\" DEFAULT 'a', photo BYTEA,
                weight REAL CHECK (weight < 100), other INTEGER REFERENCES undo_dropped (id))",
            "CREATE INDEX undo_dropped_note ON undo_dropped (lower(note)) WHERE id > 0",
            "COMMENT ON COLUMN undo_dropped.note IS 'What it cost''s'",
            "GRANT SELECT ON undo_dropped TO PUBLIC",
            "INSERT INTO undo_dropped (note, photo, weight, other) VALUES
                (E'a\nb', '\\x00ff', 0.1, NULL), (NULL, NULL, NULL, 1), ('', '', 1e-7, 2)",
        ],
        Engine::MySql => &[
            "CREATE TABLE undo_dropped (id INTEGER PRIMARY KEY AUTO_INCREMENT, note TEXT, photo BLOB,
                weight DOUBLE CHECK (weight < 100), other INTEGER, seen TIMESTAMP(3) NULL,
                KEY by_note (note(5)), FOREIGN KEY (other) REFERENCES undo_dropped (id)) ENGINE=InnoDB",
            "INSERT INTO undo_dropped VALUES (1, 'a\nb', x'00ff', 0.1, NULL, '2026-01-02 03:04:05.678'),
                (2, NULL, NULL, NULL, 1, NULL), (3, '\\! \\q', '', 1e-7, 2, NULL)",
        ],
        _ => &[
            "CREATE TABLE undo_dropped (id INTEGER PRIMARY KEY AUTOINCREMENT, note TEXT, photo,
                weight REAL CHECK (weight < 100), other INTEGER REFERENCES undo_dropped (id))",
            "CREATE INDEX undo_dropped_note ON undo_dropped (lower(note)) WHERE id > 0",
            "CREATE TRIGGER undo_dropped_new AFTER INSERT ON undo_dropped
                BEGIN UPDATE undo_dropped SET note = 'by a trigger' WHERE id = 99; END",
            "INSERT INTO undo_dropped VALUES (1, 'a
b', x'00ff', 0.1, 3), (2, NULL, '7', NULL, 1), (3, '', 7, 1e-7, 2)",
        ],
    };
    for statement in statements {
        bench.someone(statement).await;
    }
    let state = async || {
        let rows = bench.server.run(DROPPED_ROWS, 100).await.unwrap().rows;
        (rows, bench.server.run(rules_of(bench.engine), 100).await.unwrap().rows)
    };
    let start = state().await;
    let outlook = bench.server.outlook_of_statement(DROP_TABLE).await;
    assert!(matches!(outlook, Outlook::CanBeUndone { .. }), "{outlook:?}");
    let id = bench.change(DROP_TABLE).await.unwrap();
    assert!(bench.server.run(DROPPED_ROWS, 100).await.is_err());
    assert_eq!(bench.newest().state, State::Done);
    assert_eq!(bench.undo(&id).await.unwrap(), Verdict::Whole);
    assert_eq!(state().await, start);

    // Away again by undoing the undo, and back once more.
    bench.undo(&bench.newest().id).await.unwrap();
    assert!(bench.server.run(DROPPED_ROWS, 100).await.is_err());
    bench.undo(&bench.newest().id).await.unwrap();
    assert_eq!(state().await, start);

    // Somebody made another table with this name, which stays as it is.
    let id = bench.change(DROP_TABLE).await.unwrap();
    bench.someone("CREATE TABLE undo_dropped (id INTEGER PRIMARY KEY)").await;
    assert!(matches!(bench.undo(&id).await.unwrap(), Verdict::No(_)));
    assert_eq!(bench.server.run(DROPPED_ROWS, 100).await.unwrap().columns.len(), 1);
    bench.someone(DROP_TABLE).await;

    // The server refuses, so the table keeps its name and its rows, and no record stays.
    bench.someone("CREATE TABLE undo_dropped (id INTEGER PRIMARY KEY)").await;
    bench
        .someone(
            "CREATE TABLE undo_child (id INTEGER PRIMARY KEY, parent INTEGER,
        FOREIGN KEY (parent) REFERENCES undo_dropped (id))",
        )
        .await;
    let before = bench.entries().len();
    assert!(bench.change(DROP_TABLE).await.is_err());
    assert_eq!(bench.entries().len(), before);
    assert!(bench.server.run(DROPPED_ROWS, 100).await.is_ok());
    bench.someone("DROP TABLE undo_child").await;
    bench.someone(DROP_TABLE).await;
}

/// Everything about the schema that is not a value.
const SCHEMA_RULES: &str = "SELECT concat(relname, relkind, relacl, obj_description(oid)) FROM pg_class
        WHERE relnamespace = 'undo_place'::regnamespace
    UNION ALL SELECT pg_get_functiondef(oid) FROM pg_proc WHERE pronamespace = 'undo_place'::regnamespace
    UNION ALL SELECT conname || pg_get_constraintdef(oid) FROM pg_constraint
        WHERE connamespace = 'undo_place'::regnamespace
    UNION ALL SELECT enumlabel FROM pg_enum
    UNION ALL SELECT definition FROM pg_views WHERE schemaname = 'undo_place'
    UNION ALL SELECT concat(nspacl, obj_description(oid)) FROM pg_namespace WHERE nspname = 'undo_place'
    ORDER BY 1";

async fn a_dropped_schema_comes_back(bench: &Bench) {
    if bench.engine != Engine::Postgres {
        return;
    }
    const DROP: &str = "DROP SCHEMA undo_place CASCADE";
    bench.someone("DROP SCHEMA IF EXISTS undo_place CASCADE").await;
    bench.someone("DROP TABLE IF EXISTS undo_outside").await;
    for statement in [
        "CREATE SCHEMA undo_place",
        "COMMENT ON SCHEMA undo_place IS 'A place'",
        "GRANT USAGE ON SCHEMA undo_place TO PUBLIC",
        "CREATE TYPE undo_place.mood AS ENUM ('good', 'bad')",
        "CREATE TABLE undo_place.a (id SERIAL PRIMARY KEY, mood undo_place.mood, note TEXT)",
        "CREATE TABLE undo_place.b (id INTEGER REFERENCES undo_place.a (id), weight REAL)",
        "CREATE VIEW undo_place.v AS SELECT a.id, mood, note, weight FROM undo_place.a LEFT JOIN undo_place.b USING (id)",
        "CREATE FUNCTION undo_place.twice(integer) RETURNS integer LANGUAGE sql AS 'SELECT $1 * 2'",
        "INSERT INTO undo_place.a (mood, note) VALUES ('good', NULL), ('bad', '')",
        "INSERT INTO undo_place.b VALUES (1, 0.1)",
    ] {
        bench.someone(statement).await;
    }
    let state = async || {
        let rows = "SELECT *, undo_place.twice(id) FROM undo_place.v ORDER BY id";
        (bench.read(rows).await, bench.read(SCHEMA_RULES).await)
    };
    let start = state().await;
    let outlook = bench.server.outlook_of_statement(DROP).await;
    assert!(matches!(outlook, Outlook::CanBeUndone { .. }), "{outlook:?}");
    // Without CASCADE the server refuses, and nothing changes.
    assert!(bench.change("DROP SCHEMA undo_place").await.is_err());
    let id = bench.change(DROP).await.unwrap();
    assert!(bench.server.run("SELECT * FROM undo_place.v", 1).await.is_err());
    assert_eq!(bench.undo(&id).await.unwrap(), Verdict::Whole);
    assert_eq!(state().await, start);

    // Something outside would go along and not come back, so nothing is dropped.
    bench.someone("CREATE TABLE undo_outside (id INTEGER, mood undo_place.mood)").await;
    let before = bench.entries().len();
    let error = bench.change(DROP).await.unwrap_err();
    assert!(error.is::<CannotBeKept>(), "{error:#}");
    assert_eq!(bench.entries().len(), before);
    assert_eq!(state().await, start);
    bench.someone("DROP TABLE undo_outside").await;

    // The name is taken.
    let id = bench.change(DROP).await.unwrap();
    bench.someone("CREATE SCHEMA undo_place").await;
    assert!(matches!(bench.undo(&id).await.unwrap(), Verdict::No(_)));
    bench.someone("DROP SCHEMA undo_place").await;
    assert!(matches!(
        bench.server.outlook_of_statement("DROP SCHEMA public CASCADE").await,
        Outlook::CannotBeUndone(_)
    ));
}

/// Only PostgreSQL can give a database another name.
async fn a_dropped_database_comes_back(bench: &Bench) {
    if bench.engine != Engine::Postgres {
        return;
    }
    const DROP: &str = "DROP DATABASE undo_shop";
    let url = std::env::var("SWALE_TEST_POSTGRES").unwrap();
    let (server_url, _) = url.rsplit_once('/').unwrap();
    let inside = async |database: &str, statement: &str| {
        let server = Arc::new(Server::connect(&format!("{server_url}/{database}"), None).await.unwrap());
        let approval = Approval::for_test(&server, &[statement.to_owned()], None);
        server.run_and_change(approval, 100).await.unwrap()
    };
    let names = async || {
        let names = "SELECT datname FROM pg_database WHERE datname LIKE '%undo%' ORDER BY 1";
        let rows = bench.server.run(names, 100).await.unwrap().rows;
        rows.into_iter().flatten().flatten().collect::<Vec<_>>()
    };
    for name in ["undo_shop", "undo_other"] {
        bench.someone(&format!("DROP DATABASE IF EXISTS {name}")).await;
    }
    bench.someone("CREATE DATABASE undo_shop").await;
    bench.someone("COMMENT ON DATABASE undo_shop IS 'A shop'").await;
    bench.someone("ALTER DATABASE undo_shop SET work_mem = '5MB'").await;
    inside("undo_shop", "CREATE SCHEMA s").await;
    inside(
        "undo_shop",
        "CREATE TABLE s.a AS SELECT g AS id, repeat('x', g) AS b FROM generate_series(1, 1000) g",
    )
    .await;
    inside("undo_shop", "CREATE VIEW s.v AS SELECT count(*) AS n FROM s.a").await;
    let count = async |database: &str| {
        let answer = inside(database, "SELECT n, current_setting('work_mem') FROM s.v").await.result;
        answer.rows.concat().into_iter().flatten().collect::<Vec<_>>().join(" with ")
    };
    assert_eq!(count("undo_shop").await, "1000 with 5MB");

    let outlook = bench.server.outlook_of_statement(DROP).await;
    assert!(matches!(outlook, Outlook::CanBeUndone { .. }), "{outlook:?}");
    // Somebody still works in it, so it stays and keeps its name.
    let user = Server::connect(&format!("{server_url}/undo_shop"), None).await.unwrap();
    assert!(bench.change(DROP).await.is_err());
    assert_eq!(names().await, ["undo_shop"]);
    drop(user);
    tokio::time::sleep(Duration::from_millis(500)).await;

    let id = bench.change(DROP).await.unwrap();
    assert!(names().await.is_empty());
    // The name is taken, so it comes back under another one.
    bench.someone("CREATE DATABASE undo_shop").await;
    assert_eq!(bench.undo(&id).await.unwrap(), Verdict::NameTaken("undo_shop".into()));
    let (verdict, way) = bench.server.look_back_as(&id, Some("undo_other")).await.unwrap();
    assert_eq!(verdict, Verdict::Whole);
    let (way, preview) = way.unwrap();
    let approval = Approval::for_test_with_undo(&bench.server, &preview.shown, preview.more());
    bench.server.go_back(&way, &preview, approval).await.unwrap();
    assert_eq!(names().await, ["undo_other", "undo_shop"]);
    assert_eq!(count("undo_other").await, "1000 with 5MB");

    // A crash after the new name and before the end of the copy: the next look gives the old name back.
    let store = Store::open_default().unwrap();
    let hidden_name = "swale_undo_00000000000001-999999";
    bench.someone(&format!("ALTER DATABASE undo_other RENAME TO \"{hidden_name}\"")).await;
    let object = Object::Database { name: "undo_other".into() };
    let renamed = Some(Renamed { object, hidden_name: hidden_name.into() });
    let crashed = Entry {
        id: format!("{}9-999999", &Store::new_id()[..13]),
        state: State::Sent,
        renamed,
        ..bench.newest()
    };
    store.write_entry(&crashed).unwrap();
    bench.server.settle_changes(&crashed.connection_id, &crashed.database).await.unwrap();
    assert_eq!(names().await, ["undo_other", "undo_shop"]);
    assert!(bench.entries().iter().all(|entry| entry.id != crashed.id));
    for name in ["undo_shop", "undo_other"] {
        bench.someone(&format!("DROP DATABASE {name}")).await;
    }
}

/// The programs of PostgreSQL out of the container of the test, when this Mac has none.
fn borrow_tools(folder: &Path) {
    let Ok(container) = std::env::var("SWALE_TEST_POSTGRES_CONTAINER") else { return };
    let tools = folder.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    for name in ["pg_dump", "pg_restore"] {
        let script = format!(
            "#!/bin/bash\nexec /usr/bin/timeout ${{SWALE_TEST_TOOL_SECONDS:-60}} docker exec -i {container} {name} \"${{@/#--port=*/--port=5432}}\"\n"
        );
        let file = tools.join(name);
        std::fs::write(&file, script).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", tools.display(), std::env::var("PATH").unwrap());
    // Before any other thread of this program reads it.
    unsafe { std::env::set_var("PATH", path) };
}

async fn an_emptied_table_comes_back(bench: &Bench) {
    if bench.engine == Engine::Sqlite {
        return;
    }
    bench.set_up().await;
    let start = bench.state().await;
    let id = bench.change("TRUNCATE TABLE undo_notes").await.unwrap();
    assert_eq!(bench.newest().counts.deleted, 4);
    assert_ne!(bench.state().await, start);
    assert_eq!(bench.undo(&id).await.unwrap(), Verdict::Whole);
    assert_eq!(bench.state().await, start);
}

async fn edits_in_the_table_come_back(bench: &Bench) {
    bench.set_up().await;
    let start = bench.state().await;
    let table = bench.table("undo_orders").await;
    let rows = bench.rows("undo_orders").await.rows;
    let stored =
        |index: usize| StoredRow { key: row_key(&table, &rows[index]).unwrap(), cells: rows[index].clone() };
    let cell = |row: usize, column: usize, value: Option<&str>| NewCell {
        column,
        original: rows[row][column].clone(),
        value: value.map(str::to_owned),
    };
    let changes = [
        Change::Insert { cells: vec![(0, Some("tr".into())), (1, Some("9".into())), (2, Some("3".into()))] },
        Change::Update { row: stored(1), cells: vec![cell(1, 3, Some("12.5"))] },
        Change::Delete { row: stored(2) },
        // Several of each kind are read together, and one of them has another key afterwards.
        Change::Insert { cells: vec![(0, Some("tr".into())), (1, Some("10".into())), (2, Some("2".into()))] },
        Change::Update { row: stored(3), cells: vec![cell(3, 1, Some("7")), cell(3, 3, Some("8.25"))] },
    ];
    let statements = bench.server.statements(&table, &changes).unwrap();
    assert!(matches!(bench.server.outlook_of_changes(&table, &changes).await, Outlook::CanBeUndone { .. }));
    let approval = Approval::for_test_with_undo(&bench.server, &statements, None);
    bench.server.save(&table, &changes, approval).await.unwrap();
    assert_ne!(bench.state().await, start);
    assert_eq!(bench.undo(&bench.newest().id).await.unwrap(), Verdict::Whole);
    assert_eq!(bench.state().await, start);
}

async fn changes_on_top_of_each_other(bench: &Bench) {
    bench.set_up().await;
    let start = bench.state().await;
    let first = bench.change("UPDATE undo_customers SET note = 'one' WHERE id IN (1, 2)").await.unwrap();
    let second = bench.change("UPDATE undo_customers SET name = 'two' WHERE id = 1").await.unwrap();
    let third = bench.change("DELETE FROM undo_customers WHERE id = 1").await.unwrap();
    // This one has nothing to do with it.
    let other = bench.change("UPDATE undo_customers SET note = 'other' WHERE id = 3").await.unwrap();
    let verdict = bench.undo(&first).await.unwrap();
    assert_eq!(verdict, Verdict::Together(vec![third.clone(), second.clone()]));
    let states: Vec<State> = [&first, &second, &third, &other]
        .iter()
        .map(|id| bench.entries().into_iter().find(|entry| entry.id == **id).unwrap().state)
        .collect();
    assert_eq!(states, [State::Undone, State::Undone, State::Undone, State::Done]);
    assert_eq!(bench.undo(&other).await.unwrap(), Verdict::Whole);
    assert_eq!(bench.state().await, start);
}

async fn nobody_is_overwritten(bench: &Bench) {
    bench.set_up().await;
    let id = bench.change("UPDATE undo_customers SET note = 'mine'").await.unwrap();
    let (_, way) = bench.server.look_back(&id).await.unwrap();
    bench.someone("UPDATE undo_customers SET note = 'theirs' WHERE id = 2").await;

    // Looked at before the other change, so going back has to notice it by itself.
    let (way, preview) = way.unwrap();
    let approval = Approval::for_test_with_undo(&bench.server, &preview.shown, preview.more());
    let before = bench.state().await;
    let error = bench.server.go_back(&way, &preview, approval).await.unwrap_err();
    assert!(format!("{error:#}").contains("nothing was undone"), "{error:#}");
    assert_eq!(bench.state().await, before);

    assert_eq!(bench.undo(&id).await.unwrap(), Verdict::Part { changed: 1, left: 2 });
    let notes: Vec<_> =
        bench.rows("undo_customers").await.rows.into_iter().map(|row| row[2].clone()).collect();
    assert_eq!(notes, [None, Some("theirs".into()), Some("x".into())]);

    // A new row that others refer to by now must not take them along.
    let table = bench.table("undo_customers").await;
    let new = [Change::Insert { cells: vec![(0, Some("50".into())), (1, Some("new".into()))] }];
    let statements = bench.server.statements(&table, &new).unwrap();
    let approval = Approval::for_test_with_undo(&bench.server, &statements, None);
    bench.server.save(&table, &new, approval).await.unwrap();
    bench.someone("INSERT INTO undo_orders (region, id, customer) VALUES ('zz', 1, 50)").await;
    let verdict = bench.undo(&bench.newest().id).await.unwrap();
    assert!(matches!(verdict, Verdict::No(_)), "{verdict:?}");

    let id = bench.change("DELETE FROM undo_notes WHERE id = 4").await.unwrap();
    bench.someone("ALTER TABLE undo_notes ADD COLUMN later INTEGER").await;
    let verdict = bench.undo(&id).await.unwrap();
    assert!(matches!(&verdict, Verdict::No(reason) if reason.contains("other columns")), "{verdict:?}");
}

async fn what_cannot_be_kept_does_not_run(bench: &Bench) {
    bench.set_up().await;
    bench.someone("INSERT INTO undo_marks VALUES ('no key here')").await;
    let before = bench.state().await;
    for statement in [
        "DELETE FROM undo_marks",
        "UPDATE undo_customers SET id = id + 100",
        "DELETE FROM undo_customers WHERE id IN (SELECT customer FROM undo_orders)",
        "UPDATE undo_customers SET name = upper(name)",
    ] {
        let outlook = bench.server.outlook_of_statement(statement).await;
        assert!(matches!(outlook, Outlook::CannotBeUndone(_)), "{statement}: {outlook:?}");
        let error = bench.change(statement).await.unwrap_err();
        assert!(error.is::<CannotBeKept>(), "{statement}: {error:#}");
        assert_eq!(bench.state().await, before, "{statement}");
    }
    assert!(bench.entries().iter().all(|entry| entry.state != State::Sent), "nothing half done stays listed");
}

/// As if Swale had died right before or right after the commit.
async fn a_crash_is_settled(bench: &Bench) {
    bench.set_up().await;
    let start = bench.state().await;
    let store = Store::open_default().unwrap();
    let connection = format!("test-{}", bench.engine.label());
    for did_commit in [true, false] {
        let id = bench.change("UPDATE undo_customers SET note = 'crash'").await.unwrap();
        if !did_commit {
            bench.someone("UPDATE undo_customers SET note = NULL WHERE id = 1").await;
            bench.someone("UPDATE undo_customers SET note = '' WHERE id = 2").await;
            bench.someone("UPDATE undo_customers SET note = 'x' WHERE id = 3").await;
        }
        let an_hour = 60 * 60 * 1000;
        let entry = store.entry(&id).unwrap();
        store.write_entry(&Entry { state: State::Sent, time: entry.time - an_hour, ..entry }).unwrap();
        bench.server.settle_changes(&connection, "").await.unwrap();
        if did_commit {
            assert_eq!(store.entry(&id).unwrap().state, State::Done);
            bench.undo(&id).await.unwrap();
        } else {
            assert!(store.entry(&id).is_err(), "it never happened");
        }
        assert_eq!(bench.state().await, start);
    }
}

async fn everything(bench: Bench) {
    rows_come_back(&bench).await;
    triggers_and_operators_cannot_hide_rows(&bench).await;
    a_dropped_column_comes_back(&bench).await;
    a_dropped_table_comes_back(&bench).await;
    a_dropped_schema_comes_back(&bench).await;
    a_dropped_database_comes_back(&bench).await;
    an_emptied_table_comes_back(&bench).await;
    edits_in_the_table_come_back(&bench).await;
    changes_on_top_of_each_other(&bench).await;
    nobody_is_overwritten(&bench).await;
    what_cannot_be_kept_does_not_run(&bench).await;
    a_crash_is_settled(&bench).await;
    for table in TABLES {
        bench.someone(&format!("DROP TABLE IF EXISTS {table}")).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sqlite() {
    everything(Bench::sqlite("everything").await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres() {
    let Some(bench) = Bench::server("SWALE_TEST_POSTGRES", Engine::Postgres).await else { return };
    everything(bench).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mysql() {
    let Some(bench) = Bench::server("SWALE_TEST_MYSQL", Engine::MySql).await else { return };
    everything(bench).await;
}

/// The most memory this program has taken since it was first asked, in megabytes. Looks five times a second.
fn most_memory() -> u64 {
    static MOST: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    let now = || {
        let own = std::process::id().to_string();
        let answer = Command::new("/bin/ps").args(["-o", "rss=", "-p", &own]).output().unwrap().stdout;
        String::from_utf8(answer).unwrap().trim().parse::<u64>().unwrap() / 1024
    };
    let most = MOST.get_or_init(|| {
        let most = Arc::new(AtomicU64::new(now()));
        let shared = most.clone();
        std::thread::spawn(move || {
            loop {
                shared.fetch_max(now(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        most
    });
    most.load(Ordering::Relaxed)
}

/// Alone in its program, or the number means nothing: `--ignored --exact a_gigabyte_takes_little_memory`.
/// `SWALE_TEST_MEGABYTES` makes it shorter, in steps of 64.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes minutes and a gigabyte on the disk"]
async fn a_gigabyte_takes_little_memory() {
    if let Some(bench) = Bench::server("SWALE_TEST_POSTGRES", Engine::Postgres).await {
        // Text that does not get smaller by much.
        let fill = "INSERT INTO undo_big SELECT {first} + g,
                (SELECT string_agg(md5(concat({first} + g, '/', i)), '') FROM generate_series(1, 256) i)
            FROM generate_series(1, 8192) g";
        let sum = "SELECT count(*), sum(hashtext(body)::bigint), sum(length(body)) FROM undo_big";
        // The first goes through the engine's own tool, the second row by row.
        measure(&bench, &["DROP TABLE undo_big", "TRUNCATE TABLE undo_big"], fill, sum).await;
    }
    if let Some(bench) = Bench::server("SWALE_TEST_MYSQL", Engine::MySql).await {
        let text = ["HEX(RANDOM_BYTES(1024))"; 4].join(", ");
        let fill = format!(
            "INSERT INTO undo_big SELECT {{first}} + ROW_NUMBER() OVER (), CONCAT({text})
             FROM information_schema.COLLATIONS a CROSS JOIN information_schema.COLLATIONS b LIMIT 8192"
        );
        let sum = "SELECT count(*), sum(crc32(body)), sum(length(body)) FROM undo_big";
        measure(&bench, &["TRUNCATE TABLE undo_big"], &fill, sum).await;
    }
}

async fn measure(bench: &Bench, statements: &[&str], fill: &str, sum: &str) {
    const MOST_MORE: u64 = 64;
    bench.someone("DROP TABLE IF EXISTS undo_big").await;
    bench.someone("CREATE TABLE undo_big (id INTEGER PRIMARY KEY, body TEXT)").await;
    let megabytes: u64 = std::env::var("SWALE_TEST_MEGABYTES").map_or(1024, |text| text.parse().unwrap());
    // In parts that each stay within the time limit.
    for part in 0..megabytes / 64 {
        bench.someone(&fill.replace("{first}", &(part * 8192).to_string())).await;
    }
    let state = async || bench.read(sum).await;
    let start = state().await;
    assert_eq!(start[0][2], Some((megabytes * 1024 * 1024).to_string()));
    let before = most_memory();
    for statement in statements {
        let began = Instant::now();
        let id = bench.change(statement).await.unwrap_or_else(|error| panic!("{statement}: {error:#}"));
        let kept = (began.elapsed(), bench.newest().bytes / 1024 / 1024);
        assert_eq!(bench.undo(&id).await.unwrap(), Verdict::Whole);
        println!(
            "{}, {statement}: {} MB more, {} MB on the disk, kept in {:?}, all in {:?}",
            bench.engine.label(),
            most_memory() - before,
            kept.1,
            kept.0,
            began.elapsed()
        );
        assert_eq!(state().await, start);
        assert!(most_memory() - before < MOST_MORE, "{} MB more", most_memory() - before);
    }
    bench.someone("DROP TABLE undo_big").await;
}
