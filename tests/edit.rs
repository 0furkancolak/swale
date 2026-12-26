//! Changing rows on real servers that the tests may write to. Each part is skipped without its URL:
//! `SWALE_TEST_POSTGRES`, `SWALE_TEST_MYSQL`, `SWALE_TEST_REDIS`, `SWALE_TEST_QDRANT`,
//! `SWALE_TEST_MONGODB`. SQLite needs none.
#![cfg(feature = "driver")]

use std::sync::Arc;

use bson::doc;
use swale::{
    db::{
        MAX_CELL_CHARS, Position, Row, Selection, Server, Table, ValueLength,
        edit::{Access, Change, Changed, EditRules, NewCell, StoredRow, is_cut, row_key},
    },
    guard::{self, Approval, Class, NeedsApproval},
};

const DATABASE: &str = "swale_edit_test";

/// Reads and writes like the window does.
struct Editor {
    server: Arc<Server>,
    table: Table,
    rules: EditRules,
}

impl Editor {
    async fn open(url: &str, name: &str) -> Self {
        let server = connect(url).await;
        let relations = server.relations().await.unwrap();
        let relation = relations.into_iter().find(|relation| relation.name == name).unwrap();
        let table = server.open_table(relation).await.unwrap();
        match server.access(&table).await.unwrap() {
            Access::Editable(rules) => Self { server, table, rules },
            Access::ReadOnly(reason) => panic!("{name} is read only: {reason}"),
        }
    }

    async fn rows(&self) -> Vec<Row> {
        self.server.page(&self.table, &Selection::default(), &Position::Start).await.unwrap().rows
    }

    fn column(&self, name: &str) -> usize {
        self.table.columns.iter().position(|column| column.name == name).unwrap()
    }

    fn stored(&self, row: &Row) -> StoredRow {
        StoredRow { key: row_key(&self.table, row).unwrap(), cells: row.clone() }
    }

    async fn new_cell(&self, row: &Row, column: &str, value: Option<&str>) -> NewCell {
        let column = self.column(column);
        let shown = row[column].clone();
        let is_whole = !self.rules.columns[column].is_preview && !shown.as_deref().is_some_and(is_cut);
        let original = if is_whole {
            shown
        } else {
            self.server.whole_value(&self.table, &self.stored(row).key, column).await.unwrap()
        };
        NewCell { column, original, value: value.map(str::to_owned) }
    }

    async fn update(&self, row: &Row, values: &[(&str, Option<&str>)]) -> Change {
        let mut cells = Vec::new();
        for (column, value) in values {
            cells.push(self.new_cell(row, column, *value).await);
        }
        Change::Update { row: self.stored(row), cells }
    }

    fn insert(&self, values: &[(&str, Option<&str>)]) -> Change {
        let cells = values.iter().map(|(name, value)| (self.column(name), value.map(str::to_owned)));
        Change::Insert { cells: cells.collect() }
    }

    async fn save(&self, changes: &[Change]) -> Result<Vec<Option<Row>>, String> {
        let statements =
            self.server.statements(&self.table, changes).map_err(|error| format!("{error:#}"))?;
        // A value that a statement of the guard calls unknown would ask for the name of the table.
        let has_deletes = changes.iter().any(|change| matches!(change, Change::Delete { .. }));
        if self.server.engine().speaks_sql() && !has_deletes {
            for statement in &statements {
                assert_eq!(guard::classify(self.server.engine(), statement), Class::Changes, "{statement}");
            }
        }
        let approval = Approval::for_test(&self.server, &statements, Some(changes.len() as u64));
        self.server.save(&self.table, changes, approval).await.map_err(|error| format!("{error:#}"))
    }

    async fn access_of(&self, name: &str) -> Access {
        let relations = self.server.relations().await.unwrap();
        let relation = relations.into_iter().find(|relation| relation.name == name).unwrap();
        self.server.access(&self.server.open_table(relation).await.unwrap()).await.unwrap()
    }
}

fn as_json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}

fn some(text: &str) -> Option<String> {
    Some(text.to_owned())
}

/// `None` when the variable is not set, otherwise the URL of the test's own database.
fn url_of(variable: &str) -> Option<(String, String)> {
    let Ok(server_url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    let mut url = url::Url::parse(&server_url).unwrap();
    url.set_path(DATABASE);
    Some((server_url, url.into()))
}

async fn connect(url: &str) -> Arc<Server> {
    Arc::new(Server::connect(url, None).await.unwrap())
}

async fn change(url: &str, statement: &str) {
    run_and_change(&connect(url).await, statement, None).await.unwrap();
}

async fn run_and_change(server: &Arc<Server>, statement: &str, rows: Option<u64>) -> anyhow::Result<Changed> {
    server.run_and_change(Approval::for_test(server, &[statement.to_owned()], rows), 10).await
}

async fn postgres_database() -> Option<String> {
    let (server_url, url) = url_of("SWALE_TEST_POSTGRES")?;
    static CREATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    CREATED
        .get_or_init(|| async {
            change(&server_url, &format!("DROP DATABASE IF EXISTS {DATABASE} WITH (FORCE)")).await;
            change(&server_url, &format!("CREATE DATABASE {DATABASE}")).await;
        })
        .await;
    Some(url)
}

async fn mysql_database() -> Option<String> {
    let (server_url, url) = url_of("SWALE_TEST_MYSQL")?;
    static CREATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    CREATED
        .get_or_init(|| async {
            let script = format!("DROP DATABASE IF EXISTS {DATABASE}; CREATE DATABASE {DATABASE}");
            change(&server_url, &script).await;
        })
        .await;
    Some(url)
}

const TRICKY_TEXT: &str = "O'Brien \\ \"ğüş\" 🦀 $$ -- ; /*\n\tline 2 \\' end";

/// Column type and two different values, as the server prints them.
const POSTGRES_TYPES: [(&str, &str, &str); 34] = [
    ("smallint", "-32768", "7"),
    ("bigint", "9223372036854775807", "-1"),
    ("numeric(30,10)", "12345678901234567890.0123456789", "0.0000000001"),
    ("real", "0.1", "1e+20"),
    ("double precision", "0.1", "-1.7976931348623157e+308"),
    ("boolean", "true", "false"),
    ("text", TRICKY_TEXT, ""),
    ("varchar(5)", "ğğğğğ", "a'b\\"),
    ("char(3)", "ab", "xyz"),
    ("bytea", "\\x00ff", "\\x"),
    ("date", "2026-12-25", "0044-03-15 BC"),
    ("time", "23:59:59.999999", "00:00:00"),
    ("timestamp", "2026-12-25 01:02:03.456789", "infinity"),
    ("timestamptz", "2026-12-25 01:02:03.456789+00", "-infinity"),
    ("interval", "1 year 2 mons 3 days 04:05:06.7", "-00:00:01"),
    ("uuid", "6a2f41a3-c54c-fce8-32d2-0324e1c32e22", "00000000-0000-0000-0000-000000000000"),
    ("json", "{\"b\" : 1,  \"a\": \"it's\"}", "null"),
    ("jsonb", "{\"a\": \"it's \\\\ ğ\", \"b\": [1, 2.50]}", "[]"),
    ("xml", "<a b=\"1\">it's</a>", "<c/>"),
    ("inet", "10.0.0.1/8", "::1/128"),
    ("cidr", "10.0.0.0/8", "::/0"),
    ("macaddr", "08:00:2b:01:02:03", "00:00:00:00:00:00"),
    ("point", "(1,2.5)", "(0,0)"),
    ("int[]", "{1,NULL,3}", "{}"),
    ("text[]", "{\"a,b\",\"it's \\\"x\\\"\",\"c\\\\d\"}", "{{a,b},{c,d}}"),
    ("int4range", "[1,10)", "empty"),
    ("bit(4)", "1010", "0000"),
    ("varbit", "101", ""),
    ("money", "$1,234.50", "-$0.01"),
    ("tsvector", "'cat':2 'fat':1", "''''"),
    ("\"char\"", "a", "z"),
    ("\"Odd mood\"", "it's ok", "sad"),
    ("small_text", "it's", "b"),
    ("pair", "(1,\"a,b\")", "(,)"),
];

#[tokio::test]
async fn postgres_types_round_trip() {
    let Some(url) = postgres_database().await else { return };
    let columns = POSTGRES_TYPES.iter().enumerate().map(|(index, (name, ..))| format!("c{index} {name}"));
    let columns = columns.collect::<Vec<_>>().join(", ");
    let fixture = format!(
        "CREATE TYPE \"Odd mood\" AS ENUM ('it''s ok', 'sad');
         CREATE DOMAIN small_text AS text CHECK (length(value) < 5);
         CREATE TYPE pair AS (number int, name text);
         CREATE TABLE every_type (id int PRIMARY KEY, {columns})"
    );
    change(&url, &fixture).await;
    let types: Vec<_> = POSTGRES_TYPES.iter().map(|(_, first, second)| (*first, *second)).collect();
    values_round_trip(&Editor::open(&url, "every_type").await, &types).await;

    // Every type can also be the key, which is compared with the text it was shown as.
    for (index, (name, first, second)) in POSTGRES_TYPES.iter().enumerate() {
        if ["json", "xml", "point"].contains(name) {
            continue;
        }
        let table = format!("key_{index}");
        change(&url, &format!("CREATE TABLE {table} (k {name} PRIMARY KEY, note text)")).await;
        keys_round_trip(&Editor::open(&url, &table).await, name, first, second).await;
    }
}

const MYSQL_TYPES: [(&str, &str, &str); 24] = [
    ("tinyint", "-128", "7"),
    ("bigint", "9223372036854775807", "-9007199254740993"),
    ("bigint unsigned", "18446744073709551615", "0"),
    ("decimal(30,10)", "12345678901234567890.0123456789", "0.0000000001"),
    ("float", "0.1", "1.5"),
    ("double", "0.1", "-1.7976931348623157e308"),
    ("bit(10)", "1023", "0"),
    ("varchar(60)", TRICKY_TEXT, ""),
    ("char(3)", "ab", "xyz"),
    ("text", TRICKY_TEXT, "%_"),
    ("longtext", "ğ", "\\"),
    ("varbinary(8)", "0x00ff27", "0x"),
    ("blob", "0x5c275c", "0x00"),
    ("date", "2026-12-25", "1000-01-01"),
    ("time(3)", "-838:59:58.000", "00:00:00.001"),
    ("datetime(6)", "2026-12-25 01:02:03.456789", "1000-01-01 00:00:00.000000"),
    ("timestamp(3)", "2026-12-25 01:02:03.456", "1970-01-02 00:00:00.000"),
    ("year", "2026", "1901"),
    ("enum('it''s ok','2','sad')", "it's ok", "2"),
    ("set('a','b','c')", "a,c", ""),
    ("json", "{\"a\": \"it's \\\\ ğ\", \"b\": [1, 2.5]}", "[]"),
    ("binary(2)", "0x0a00", "0xffff"),
    ("mediumint", "-5", "8388607"),
    ("tinytext", "a;b", "-- c"),
];

#[tokio::test]
async fn mysql_types_round_trip() {
    let Some(url) = mysql_database().await else { return };
    let columns = MYSQL_TYPES.iter().enumerate().map(|(index, (name, ..))| format!("c{index} {name} NULL"));
    let columns = columns.collect::<Vec<_>>().join(", ");
    change(&url, &format!("CREATE TABLE every_type (id int PRIMARY KEY, {columns}) CHARACTER SET utf8mb4"))
        .await;
    let types: Vec<_> = MYSQL_TYPES.iter().map(|(_, first, second)| (*first, *second)).collect();
    values_round_trip(&Editor::open(&url, "every_type").await, &types).await;

    for (index, (name, first, second)) in MYSQL_TYPES.iter().enumerate() {
        if ["float", "double", "json", "text", "longtext", "tinytext", "blob"].contains(name) {
            continue;
        }
        let table = format!("key_{index}");
        change(
            &url,
            &format!("CREATE TABLE {table} (k {name} PRIMARY KEY, note text) CHARACTER SET utf8mb4"),
        )
        .await;
        keys_round_trip(&Editor::open(&url, &table).await, name, first, second).await;
    }
}

/// Stores, changes and clears one value per column, reading each back the way the grid does.
async fn values_round_trip(editor: &Editor, types: &[(&str, &str)]) {
    let names: Vec<String> = (0..types.len()).map(|index| format!("c{index}")).collect();
    let id = ("id", Some("1"));
    let first = names.iter().zip(types).map(|(name, (first, _))| (name.as_str(), Some(*first)));
    let insert = editor.insert(&std::iter::once(id).chain(first).collect::<Vec<_>>());
    let stored = editor.save(&[insert]).await.unwrap().remove(0).unwrap();
    let expected: Row = types.iter().map(|(first, _)| some(first)).collect();
    assert_eq!(stored[1..], expected);
    assert_eq!(editor.rows().await, [stored.clone()]);

    let second: Vec<_> =
        names.iter().zip(types).map(|(name, (_, second))| (name.as_str(), Some(*second))).collect();
    let update = editor.update(&stored, &second).await;
    let stored = editor.save(&[update]).await.unwrap().remove(0).unwrap();
    let expected: Row = types.iter().map(|(_, second)| some(second)).collect();
    assert_eq!(stored[1..], expected);

    // An export reads the same text without the cut.
    let whole = Selection { value_length: ValueLength::Whole, ..Selection::default() };
    let whole = editor.server.page(&editor.table, &whole, &Position::Start).await.unwrap();
    assert_eq!(whole.rows, [stored.clone()]);

    let nothing: Vec<_> = names.iter().map(|name| (name.as_str(), None)).collect();
    let update = editor.update(&stored, &nothing).await;
    let stored = editor.save(&[update]).await.unwrap().remove(0).unwrap();
    assert!(stored[1..].iter().all(Option::is_none));
}

async fn keys_round_trip(editor: &Editor, name: &str, first: &str, second: &str) {
    let insert = editor.insert(&[("k", Some(first)), ("note", Some("n"))]);
    let stored = editor.save(&[insert]).await.unwrap_or_else(|error| panic!("{name}: {error}"));
    let row = stored[0].clone().unwrap_or_else(|| panic!("{name}: the new row was not found"));
    // The key itself is edited together with another value.
    let update = editor.update(&row, &[("k", Some(second)), ("note", Some("m"))]).await;
    let stored = editor.save(&[update]).await.unwrap_or_else(|error| panic!("{name}: {error}"));
    let row = stored[0].clone().unwrap_or_else(|| panic!("{name}: the renamed row was not found"));
    assert_eq!(row, [some(second), some("m")], "{name}");
    let delete = Change::Delete { row: editor.stored(&row) };
    editor.save(&[delete]).await.unwrap_or_else(|error| panic!("{name}: {error}"));
    assert!(editor.rows().await.is_empty(), "{name}");
}

#[tokio::test]
async fn postgres_saves_all_or_nothing() {
    let Some(url) = postgres_database().await else { return };
    let fixture = r#"
        CREATE TABLE "Odd ""stock" (
            region text, "left" int, note text, amount numeric(5,2) NOT NULL DEFAULT 1.5,
            doubled numeric GENERATED ALWAYS AS (amount * 2) STORED, seen int NOT NULL DEFAULT 0,
            PRIMARY KEY (region, "left"));
        INSERT INTO "Odd ""stock" (region, "left", note)
            SELECT r, n, repeat('ğ', 600) FROM unnest(ARRAY['eu', 'us']) r, generate_series(1, 3) n;
        CREATE FUNCTION count_change() RETURNS trigger LANGUAGE plpgsql AS
            'BEGIN NEW.seen := OLD.seen + 1; RETURN NEW; END';
        CREATE TRIGGER counting BEFORE UPDATE ON "Odd ""stock" FOR EACH ROW EXECUTE FUNCTION count_change();
        CREATE TABLE numbered (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, note text);
        CREATE TABLE keyless (note text);
        CREATE VIEW stock_view AS SELECT * FROM "Odd ""stock";
        CREATE TABLE skipping (id int PRIMARY KEY);
        INSERT INTO skipping VALUES (1);
        CREATE FUNCTION skip() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END';
        CREATE TRIGGER skipping BEFORE DELETE ON skipping FOR EACH ROW EXECUTE FUNCTION skip()"#;
    change(&url, fixture).await;
    let editor = Editor::open(&url, "Odd \"stock").await;
    all_or_nothing(&editor, &url, r#""Odd ""stock""#, r#""left""#).await;

    let skipping = Editor::open(&url, "skipping").await;
    let row = skipping.rows().await.remove(0);
    let error = skipping.save(&[Change::Delete { row: skipping.stored(&row) }]).await.unwrap_err();
    assert!(error.contains("changed 0 rows instead of one"), "{error}");
}

#[tokio::test]
async fn mysql_saves_all_or_nothing() {
    let Some(url) = mysql_database().await else { return };
    let fixture = "
        CREATE TABLE `Odd ``stock` (
            region varchar(9), `left` int, note text, amount decimal(5,2) NOT NULL DEFAULT 1.5,
            doubled decimal(7,2) AS (amount * 2) STORED, seen int NOT NULL DEFAULT 0,
            PRIMARY KEY (region, `left`)) CHARACTER SET utf8mb4;
        INSERT INTO `Odd ``stock` (region, `left`, note) VALUES
            ('eu', 1, REPEAT('ğ', 600)), ('eu', 2, REPEAT('ğ', 600)), ('eu', 3, REPEAT('ğ', 600)),
            ('us', 1, REPEAT('ğ', 600)), ('us', 2, REPEAT('ğ', 600)), ('us', 3, REPEAT('ğ', 600));
        CREATE TRIGGER counting BEFORE UPDATE ON `Odd ``stock` FOR EACH ROW SET NEW.seen = OLD.seen + 1;
        CREATE TABLE numbered (id int AUTO_INCREMENT PRIMARY KEY, note text);
        CREATE TABLE keyless (note text);
        CREATE VIEW stock_view AS SELECT * FROM `Odd ``stock`;
        CREATE TABLE unsafe_storage (id int PRIMARY KEY) ENGINE = MyISAM;
        CREATE TABLE by_float (id float PRIMARY KEY)";
    change(&url, fixture).await;
    let editor = Editor::open(&url, "Odd `stock").await;
    all_or_nothing(&editor, &url, "`Odd ``stock`", "`left`").await;
    for name in ["unsafe_storage", "by_float"] {
        assert!(matches!(editor.access_of(name).await, Access::ReadOnly(_)), "{name}");
    }
}

/// `sql_table` and `sql_left` are quoted for the engine.
async fn all_or_nothing(editor: &Editor, url: &str, sql_table: &str, sql_left: &str) {
    let row = async |region: &str, left: &str| {
        let is_wanted = |row: &Row| row[0].as_deref() == Some(region) && row[1].as_deref() == Some(left);
        editor.rows().await.into_iter().find(is_wanted).unwrap_or_else(|| panic!("no row {region} {left}"))
    };
    let long_note = "ğ".repeat(600);
    assert!(editor.rules.columns[editor.column("doubled")].locked.is_some());
    assert!(editor.rules.columns[editor.column("amount")].has_default);

    // One statement of each kind. The trigger and the defaults show in what comes back.
    let changes = [
        editor.insert(&[("region", Some("eu")), ("left", Some("9"))]),
        editor.update(&row("eu", "1").await, &[("note", Some(TRICKY_TEXT)), ("amount", Some("2.25"))]).await,
        Change::Delete { row: editor.stored(&row("us", "3").await) },
    ];
    let stored = editor.save(&changes).await.unwrap();
    assert_eq!(stored[0].as_ref().unwrap()[2..], [None, some("1.50"), some("3.00"), some("0")]);
    assert_eq!(stored[1].as_ref().unwrap()[2..], [some(TRICKY_TEXT), some("2.25"), some("4.50"), some("1")]);
    assert!(stored[2].is_none());
    assert_eq!(editor.rows().await.len(), 6);
    assert_eq!(row("us", "1").await[5], some("0"), "a row with half of the key was changed");

    // Both parts of the key change, and the other column stays whole although only its start was read.
    let update = editor.update(&row("eu", "2").await, &[("region", Some("a'b")), ("left", Some("20"))]).await;
    let moved = editor.save(&[update]).await.unwrap().remove(0).unwrap();
    assert_eq!((moved[0].as_deref(), moved[1].as_deref()), (Some("a'b"), Some("20")));
    assert_eq!(moved[2].as_ref().unwrap().chars().count(), MAX_CELL_CHARS + 1);
    let key = editor.stored(&moved).key;
    let whole = editor.server.whole_value(&editor.table, &key, 2).await.unwrap();
    assert_eq!(whole.as_deref(), Some(long_note.as_str()), "a cut value was saved");

    // A long value is edited whole.
    let longer = format!("{long_note}!");
    let update = editor.update(&moved, &[("note", Some(&longer))]).await;
    editor.save(&[update]).await.unwrap();
    assert_eq!(editor.server.whole_value(&editor.table, &key, 2).await.unwrap(), Some(longer));

    // When one change fails, the ones before it are undone and the reason names the row.
    let before = editor.rows().await;
    let failing = [
        Change::Delete { row: editor.stored(&row("us", "1").await) },
        editor.update(&row("us", "2").await, &[("note", Some("changed"))]).await,
        editor.update(&row("eu", "3").await, &[("amount", Some("123456"))]).await,
    ];
    let error = editor.save(&failing).await.unwrap_err();
    assert!(error.starts_with("Row region = eu, left = 3: "), "{error}");
    let duplicate = editor.insert(&[("region", Some("us")), ("left", Some("1"))]);
    let error = editor.save(&[failing[1].clone(), duplicate]).await.unwrap_err();
    assert!(error.starts_with("New row: ") && error.to_lowercase().contains("duplicate"), "{error}");
    let too_long = editor.update(&row("us", "2").await, &[("amount", Some("abc"))]).await;
    assert!(editor.save(&[too_long]).await.is_err(), "text was stored as a number");
    assert_eq!(editor.rows().await, before);

    // Someone else changes another column, then the end of a long value, then deletes the row.
    let stale = row("us", "1").await;
    let update = editor.update(&stale, &[("note", Some("mine"))]).await;
    let and_other = editor.update(&row("us", "2").await, &[("note", Some("mine"))]).await;
    change(url, &format!("UPDATE {sql_table} SET amount = 9 WHERE region = 'us' AND {sql_left} = 1")).await;
    let error = editor.save(&[and_other.clone(), update]).await.unwrap_err();
    assert!(
        error.contains("left = 1 was changed on the server meanwhile")
            && error.contains("amount is now 9.00")
    );
    assert_ne!(row("us", "2").await[2], some("mine"), "the change before the conflict was kept");
    change(url, &format!("UPDATE {sql_table} SET note = CONCAT(note, 'x'), seen = 0 WHERE {sql_left} = 2"))
        .await;
    let current = row("us", "2").await;
    let Change::Update { cells, .. } = and_other else { unreachable!() };
    let error = editor.save(&[Change::Update { row: editor.stored(&current), cells }]).await.unwrap_err();
    assert!(error.contains("note is now"), "a change after the cut was missed: {error}");
    change(url, &format!("DELETE FROM {sql_table} WHERE {sql_left} = 2")).await;
    let error = editor.save(&[Change::Delete { row: editor.stored(&current) }]).await.unwrap_err();
    assert!(error.contains("no longer exists"), "{error}");

    // Numbers that the server gives out come back too.
    let numbered = Editor::open(url, "numbered").await;
    let changes = [numbered.insert(&[]), numbered.insert(&[("note", Some("two"))])];
    let stored = numbered.save(&changes).await.unwrap();
    assert_eq!(stored, [Some(vec![some("1"), None]), Some(vec![some("2"), some("two")])]);

    for (name, reason) in [("keyless", "no primary key"), ("stock_view", "a view")] {
        let Access::ReadOnly(why) = editor.access_of(name).await else { panic!("{name} can be edited") };
        assert!(why.contains(reason), "{why}");
    }
    typed_changes(&editor.server, sql_table).await;
}

/// `run` refuses, `run_and_change` counts, and afterwards `run` refuses again.
async fn typed_changes(server: &Arc<Server>, sql_table: &str) {
    let update = format!("UPDATE {sql_table} SET amount = 3 WHERE region = 'us'");
    let refused = async |statement: &str| {
        let error = server.run(statement, 10).await.unwrap_err();
        assert!(error.is::<NeedsApproval>(), "{statement}: {error}");
    };
    refused(&update).await;
    refused(&format!("START TRANSACTION READ WRITE; {update}; COMMIT")).await;
    let changed = run_and_change(server, &format!("SELECT 1; {update}; {update}"), None).await.unwrap();
    assert_eq!(changed.affected_rows, Some(2));
    assert_eq!(changed.result.rows, [[some("1")]]);
    let error = run_and_change(server, &format!("BEGIN; DELETE FROM {sql_table}"), None).await.unwrap_err();
    assert!(error.to_string().contains("Add COMMIT"), "{error}");
    let count = server.run(&format!("SELECT count(*) FROM {sql_table}"), 1).await.unwrap();
    assert_ne!(count.rows[0][0], some("0"), "an unfinished transaction deleted the rows");
    refused(&update).await;

    // Only the number of rows that the person saw.
    let delete = format!("DELETE FROM {sql_table} WHERE region = 'us'");
    let error = run_and_change(server, &delete, Some(2)).await.unwrap_err();
    assert_eq!(error.to_string(), "This hit 1 rows instead of 2, so it was undone");
    let after = server.run(&format!("SELECT count(*) FROM {sql_table}"), 1).await.unwrap();
    assert_eq!(after.rows, count.rows);
    assert_eq!(run_and_change(server, &update, Some(1)).await.unwrap().affected_rows, Some(1));
}

#[tokio::test]
async fn redis_edits_strings_hashes_and_ttl() {
    let Ok(url) = std::env::var("SWALE_TEST_REDIS") else { return };
    let mut url = url::Url::parse(&url).unwrap();
    url.set_path("13");
    let editor = {
        let server = connect(url.as_str()).await;
        for command in [
            "FLUSHDB",
            "SET text \"it's ğ\\n2\" EX 1000",
            "HSET hash name Ada age 36 gone x",
            "RPUSH list a b c",
            "SET bytes \"\\xff\"",
            "SET doomed 1",
        ] {
            run_and_change(&server, command, None).await.unwrap();
        }
        Editor::open(url.as_str(), "keys").await
    };
    let send = async |command: &str| run_and_change(&editor.server, command, None).await.unwrap();
    let get = async |command: &str| editor.server.run(command, 10).await.unwrap().rows[0][0].clone();
    let row =
        async |key: &str| editor.rows().await.into_iter().find(|row| row[0].as_deref() == Some(key)).unwrap();
    assert!(editor.server.run("SET text x", 1).await.unwrap_err().is::<NeedsApproval>());

    let text = editor.update(&row("text").await, &[("value", Some("new 'ş' \"q\""))]).await;
    let new_hash = r#"{"name": "Ada L", "age": "36", "born": "1815"}"#;
    let hash = editor.update(&row("hash").await, &[("value", Some(new_hash)), ("ttl", Some("500"))]).await;
    let doomed = Change::Delete { row: editor.stored(&row("doomed").await) };
    let changes = [text, hash, doomed];
    let shown = editor.server.statements(&editor.table, &changes).unwrap();
    assert_eq!(
        shown,
        [
            r#"SET text "new 'ş' \"q\"" KEEPTTL"#,
            r#"HSET hash born 1815 name "Ada L""#,
            "HDEL hash gone",
            "EXPIRE hash 500",
            "DEL doomed"
        ]
    );
    let stored = editor.save(&changes).await.unwrap();
    assert_eq!(stored[0].as_ref().unwrap()[4], some("new 'ş' \"q\""));
    assert!(stored[0].as_ref().unwrap()[2].is_some(), "the time to live was lost");
    assert!(stored[1].as_ref().unwrap()[2].is_some());
    assert_eq!(get("HLEN hash").await, some("3"));
    assert_eq!(get("EXISTS doomed").await, some("0"));

    let forever = editor.update(&row("text").await, &[("ttl", None)]).await;
    assert_eq!(editor.save(&[forever]).await.unwrap()[0].as_ref().unwrap()[2], None);

    // A change by someone else, to the value or to the kind, keeps everything as it is.
    let first = editor.update(&row("text").await, &[("value", Some("mine"))]).await;
    let second = editor.update(&row("hash").await, &[("value", Some(r#"{"a": "b"}"#))]).await;
    send("HSET hash age 37").await;
    let error = editor.save(&[first.clone(), second]).await.unwrap_err();
    assert!(error.contains("Row key = hash was changed"), "{error}");
    assert_eq!(get("GET text").await, some("new 'ş' \"q\""));
    send("DEL text").await;
    let error = editor.save(&[first]).await.unwrap_err();
    assert!(error.contains("no longer exists"), "{error}");

    for key in ["list", "bytes"] {
        let whole = editor.server.whole_value(&editor.table, &[key.to_owned()], editor.column("value")).await;
        assert!(whole.is_err(), "{key} cannot be edited as text");
    }
    let long = "x".repeat(700);
    for command in [
        format!("SET long {long}"),
        format!("RPUSH list {long}"),
        "ZADD zset 1.5 m".into(),
        "XADD stream 1-1 f v".into(),
    ] {
        send(&command).await;
    }
    let selection = Selection { value_length: ValueLength::Whole, ..Selection::default() };
    let page = editor.server.page(&editor.table, &selection, &Position::Start).await.unwrap();
    let whole =
        |key: &str| page.rows.iter().find(|row| row[0].as_deref() == Some(key)).unwrap()[4].clone().unwrap();
    assert_eq!(whole("long"), long);
    assert_eq!(whole("list"), format!(r#"["a","b","c","{long}"]"#));
    assert_eq!(as_json(&whole("hash")), as_json(r#"{"age":"37","born":"1815","name":"Ada L"}"#));
    assert_eq!(as_json(&whole("zset")), as_json(r#"[{"member":"m","score":"1.5"}]"#));
    assert_eq!(as_json(&whole("stream")), as_json(r#"[{"fields":[["f","v"]],"id":"1-1"}]"#));
}

#[tokio::test]
async fn qdrant_edits_payloads_and_deletes_points() {
    let Ok(url) = std::env::var("SWALE_TEST_QDRANT") else { return };
    let server = connect(&url).await;
    let send = async |request: &str| run_and_change(&server, request, None).await.unwrap();
    _ = run_and_change(&server, "DELETE /collections/swale_edit", None).await;
    send(r#"PUT /collections/swale_edit {"vectors": {"size": 5, "distance": "Dot"}}"#).await;
    let long = "ğ".repeat(700);
    send(&format!(
        r#"PUT /collections/swale_edit/points?wait=true {{"points": [
            {{"id": 1, "vector": [1, 2, 3, 4, 5], "payload": {{"city": "Berlin", "note": "{long}"}}}},
            {{"id": 2, "vector": [1, 2, 3, 4, 5], "payload": {{"city": "Rome"}}}},
            {{"id": 3, "vector": [1, 2, 3, 4, 5]}}]}}"#
    ))
    .await;
    let refused = server.run("DELETE /collections/swale_edit", 1).await.unwrap_err();
    assert!(refused.is::<NeedsApproval>());

    let editor = Editor::open(&url, "swale_edit").await;
    let rows = editor.rows().await;
    let new_payload = format!(r#"{{"city": "O'Hare", "note": "{long}", "n": 1}}"#);
    let changes = [
        editor.update(&rows[0], &[("payload", Some(&new_payload))]).await,
        Change::Delete { row: editor.stored(&rows[1]) },
        editor.update(&rows[2], &[("payload", Some(r#"{"city": "Oslo"}"#))]).await,
    ];
    let stored = editor.save(&changes).await.unwrap();
    assert_eq!(stored[0].as_ref().unwrap()[editor.column("city")], some("O'Hare"));
    assert_eq!(stored[2].as_ref().unwrap()[editor.column("city")], some("Oslo"));
    let payload = editor.column("payload");
    let whole = editor.server.whole_value(&editor.table, &["1".into()], payload).await.unwrap().unwrap();
    assert_eq!(as_json(&whole), as_json(&new_payload));

    let rows = editor.rows().await;
    assert_eq!(rows.len(), 2);
    let stale = editor.update(&rows[1], &[("payload", Some("{}"))]).await;
    send(r#"POST /collections/swale_edit/points/payload?wait=true {"payload": {"city": "Bergen"}, "points": [3]}"#).await;
    let error = editor.save(&[Change::Delete { row: editor.stored(&rows[0]) }, stale]).await.unwrap_err();
    assert!(error.contains("id = 3 was changed"), "{error}");
    assert_eq!(editor.rows().await.len(), 2, "the change before the conflict was kept");

    let selection = Selection { value_length: ValueLength::Whole, ..Selection::default() };
    let page = editor.server.page(&editor.table, &selection, &Position::Start).await.unwrap();
    assert_eq!(page.rows[0].last().unwrap().as_deref(), Some("[1.0,2.0,3.0,4.0,5.0]"));
    send("DELETE /collections/swale_edit").await;
}

/// Its own file, so this needs no server. The folder is removed at the end of a test that passed.
fn sqlite_file(name: &str, fixture: &str) -> (std::path::PathBuf, String) {
    let folder = std::env::temp_dir().join(format!("swale edit {name} {}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("rows.db");
    rusqlite::Connection::open(&file).unwrap().execute_batch(fixture).unwrap();
    let url = swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap();
    (folder, url)
}

const SQLITE_TYPES: [(&str, &str, &str); 9] = [
    ("INTEGER", "9223372036854775807", "-1"),
    ("REAL", "0.1", "-2.0"),
    ("NUMERIC", "12", "0.5"),
    ("TEXT", TRICKY_TEXT, "0x00ff"),
    ("VARCHAR(5)", "007", ""),
    ("BLOB", "0x00ff27", "0x"),
    ("DATETIME", "2026-12-25 01:02:03", "now"),
    ("", "7", "it's"),
    ("BOOLEAN", "1", "0"),
];

#[tokio::test]
async fn sqlite_types_round_trip() {
    let columns = SQLITE_TYPES.iter().enumerate().map(|(index, (name, ..))| format!("c{index} {name}"));
    let mut fixture = format!(
        "CREATE TABLE every_type (id INTEGER PRIMARY KEY, {});",
        columns.collect::<Vec<_>>().join(", ")
    );
    for (index, (name, ..)) in SQLITE_TYPES.iter().enumerate() {
        fixture += &format!("CREATE TABLE key_{index} (k {name} PRIMARY KEY, note TEXT);");
    }
    let (folder, url) = sqlite_file("types", &fixture);
    let types: Vec<_> = SQLITE_TYPES.iter().map(|(_, first, second)| (*first, *second)).collect();
    let editor = Editor::open(&url, "every_type").await;
    values_round_trip(&editor, &types).await;

    // The kind of each value is kept, not only how it looks.
    let values: Vec<_> = [("id", "2"), ("c0", "5"), ("c3", "5"), ("c5", "0x05"), ("c7", "5"), ("c4", "0x05")]
        .map(|(name, value)| (name, Some(value)))
        .into();
    editor.save(&[editor.insert(&values)]).await.unwrap();
    let kinds =
        "SELECT typeof(c0), typeof(c3), typeof(c5), typeof(c7), typeof(c4) FROM every_type WHERE id = 2";
    let kinds = editor.server.run(kinds, 1).await.unwrap().rows.remove(0);
    assert_eq!(kinds, ["integer", "text", "blob", "integer", "text"].map(some));

    for (index, (name, first, second)) in SQLITE_TYPES.iter().enumerate() {
        let table = format!("key_{index}");
        if name.is_empty() {
            assert!(matches!(editor.access_of(&table).await, Access::ReadOnly(_)), "a key without a type");
            continue;
        }
        keys_round_trip(&Editor::open(&url, &table).await, name, first, second).await;
    }
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[tokio::test]
async fn sqlite_saves_all_or_nothing() {
    let (folder, url) = sqlite_file(
        "saving",
        r#"
        CREATE TABLE "Odd ""stock" (
            region TEXT, "left" INTEGER, note TEXT, amount NUMERIC NOT NULL DEFAULT 1.5 CHECK (amount < 1000),
            doubled NUMERIC AS (amount * 2) STORED, seen INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (region, "left"));
        INSERT INTO "Odd ""stock" (region, "left", note)
            SELECT r.value, n.value, replace(hex(zeroblob(300)), '0', 'ğ')
            FROM json_each('["eu", "us"]') r, json_each('[1, 2, 3]') n;
        CREATE TRIGGER counting AFTER UPDATE OF note ON "Odd ""stock"
            BEGIN UPDATE "Odd ""stock" SET seen = seen + 1 WHERE region = NEW.region AND "left" = NEW."left"; END;
        CREATE TABLE numbered (id INTEGER PRIMARY KEY, note TEXT);
        CREATE TABLE child (id INTEGER PRIMARY KEY, parent INTEGER REFERENCES numbered);
        CREATE TABLE keyless (note TEXT);
        CREATE VIEW stock_view AS SELECT * FROM "Odd ""stock";
        CREATE VIRTUAL TABLE words USING fts5(body);
        CREATE TABLE skipping (id INTEGER PRIMARY KEY, note TEXT);
        INSERT INTO skipping VALUES (1, X'00ff');
        CREATE TRIGGER skipping BEFORE DELETE ON skipping BEGIN SELECT RAISE(IGNORE); END;
        "#,
    );
    let editor = Editor::open(&url, "Odd \"stock").await;
    let row = async |region: &str, left: &str| {
        let is_wanted = |row: &Row| row[0].as_deref() == Some(region) && row[1].as_deref() == Some(left);
        editor.rows().await.into_iter().find(is_wanted).unwrap_or_else(|| panic!("no row {region} {left}"))
    };
    assert!(editor.rules.columns[editor.column("doubled")].locked.is_some());
    assert!(!editor.rules.columns[0].accepts_null, "a key without a value names no row");

    // One statement of each kind. The trigger and the defaults show in what comes back.
    let changes = [
        editor.insert(&[("region", Some("eu")), ("left", Some("9"))]),
        editor.update(&row("eu", "1").await, &[("note", Some(TRICKY_TEXT)), ("amount", Some("2.25"))]).await,
        Change::Delete { row: editor.stored(&row("us", "3").await) },
    ];
    let stored = editor.save(&changes).await.unwrap();
    assert_eq!(stored[0].as_ref().unwrap()[2..], [None, some("1.5"), some("3"), some("0")]);
    assert_eq!(stored[1].as_ref().unwrap()[2..], [some(TRICKY_TEXT), some("2.25"), some("4.5"), some("1")]);
    assert!(stored[2].is_none());
    assert_eq!(editor.rows().await.len(), 6);
    assert_eq!(row("us", "1").await[5], some("0"), "a row with half of the key was changed");

    // The key changes, and the note stays whole although only its start was read.
    let update = editor.update(&row("eu", "2").await, &[("region", Some("a'b"))]).await;
    let moved = editor.save(&[update]).await.unwrap().remove(0).unwrap();
    assert!(is_cut(moved[2].as_ref().unwrap()));
    let whole = editor.server.whole_value(&editor.table, &editor.stored(&moved).key, 2).await.unwrap();
    assert_eq!(whole, Some("ğ".repeat(600)), "a cut value was saved");

    // When one change fails, the ones before it are undone and the reason names the row.
    let before = editor.rows().await;
    let first = editor.update(&row("us", "2").await, &[("note", Some("changed"))]).await;
    for (value, reason) in [("123456", "CHECK"), ("12a", "takes a number")] {
        let failing = editor.update(&row("eu", "3").await, &[("amount", Some(value))]).await;
        let error = editor.save(&[first.clone(), failing]).await.unwrap_err();
        assert!(error.contains(reason), "{error}");
    }
    let duplicate = editor.insert(&[("region", Some("us")), ("left", Some("1"))]);
    let error = editor.save(&[first.clone(), duplicate]).await.unwrap_err();
    assert!(error.starts_with("New row: ") && error.contains("UNIQUE"), "{error}");
    assert_eq!(editor.rows().await, before);

    // Another program changes the end of the long value, which the grid never showed, then deletes the row.
    let other = rusqlite::Connection::open(folder.join("rows.db")).unwrap();
    other
        .execute_batch(r#"UPDATE "Odd ""stock" SET note = note || 'x' WHERE region = 'us' AND "left" = 2"#)
        .unwrap();
    let error = editor.save(&[first.clone()]).await.unwrap_err();
    assert!(error.contains("left = 2 was changed on the server meanwhile"), "{error}");
    other.execute_batch(r#"DELETE FROM "Odd ""stock" WHERE "left" = 2"#).unwrap();
    let error = editor.save(&[first]).await.unwrap_err();
    assert!(error.contains("no longer exists"), "{error}");

    let numbered = Editor::open(&url, "numbered").await;
    let stored =
        numbered.save(&[numbered.insert(&[]), numbered.insert(&[("note", Some("two"))])]).await.unwrap();
    assert_eq!(stored, [Some(vec![some("1"), None]), Some(vec![some("2"), some("two")])]);
    let child = Editor::open(&url, "child").await;
    let error = child.save(&[child.insert(&[("parent", Some("7"))])]).await.unwrap_err();
    assert!(error.contains("FOREIGN KEY"), "{error}");

    let skipping = Editor::open(&url, "skipping").await;
    let kept = skipping.rows().await.remove(0);
    let error = skipping.save(&[Change::Delete { row: skipping.stored(&kept) }]).await.unwrap_err();
    assert!(error.contains("changed 0 rows instead of one"), "{error}");
    let update = skipping.update(&kept, &[("note", Some("0x00fe"))]).await;
    let error = skipping.save(&[update]).await.unwrap_err();
    assert!(error.contains("holds bytes"), "{error}");

    for (name, reason) in [("keyless", "no primary key"), ("stock_view", "a view"), ("words", "virtual")] {
        let Access::ReadOnly(why) = editor.access_of(name).await else { panic!("{name} can be edited") };
        assert!(why.contains(reason), "{why}");
    }
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
}

#[tokio::test]
async fn mongodb_edits_fields_and_deletes_documents() {
    let Ok(server_url) = std::env::var("SWALE_TEST_MONGODB") else { return };
    let setup = mongodb::Client::with_uri_str(&server_url).await.unwrap().database(DATABASE);
    setup.drop().await.unwrap();
    let long = "ğ".repeat(700);
    let id = bson::oid::ObjectId::from_bytes([7; 12]);
    let at = bson::DateTime::from_millis(1_000);
    let people = setup.collection::<bson::Document>("people");
    people
        .insert_many([
            doc! { "_id": id, "name": &long, "age": 41, "visits": 5_000_000_000_i64, "score": 1.0, "ok": true,
            "at": at, "tags": ["a"], "a.b": "dotted" },
            doc! { "_id": bson::oid::ObjectId::from_bytes([8; 12]), "name": "Rome", "age": 5 },
            doc! { "_id": bson::oid::ObjectId::from_bytes([9; 12]), "name": "Oslo", "age": bson::Bson::Null },
        ])
        .await
        .unwrap();
    let url = format!("{server_url}/{DATABASE}?authSource=admin");
    let editor = Editor::open(&url, "people").await;
    for name in ["_id", "tags", "a.b"] {
        assert!(editor.rules.columns[editor.column(name)].locked.is_some(), "{name}");
    }
    let rows = editor.rows().await;
    let new_values = [
        ("name", Some(TRICKY_TEXT)),
        ("age", Some("42")),
        ("visits", Some("7")),
        ("score", Some("2.5")),
        ("ok", Some("false")),
        ("at", Some("2026-12-25T01:02:03Z")),
    ];
    let changes = [
        editor.update(&rows[0], &new_values).await,
        Change::Delete { row: editor.stored(&rows[1]) },
        editor.update(&rows[2], &[("age", Some("1")), ("name", None)]).await,
    ];
    let stored = editor.save(&changes).await.unwrap();
    for (name, value) in new_values {
        assert_eq!(stored[0].as_ref().unwrap()[editor.column(name)].as_deref(), value);
    }
    assert!(stored[1].is_none());
    let first = people.find_one(doc! { "_id": id }).await.unwrap().unwrap();
    // Every type stays, and so do the fields that were not edited.
    let expected = doc! { "_id": id, "name": TRICKY_TEXT, "age": 42, "visits": 7_i64, "score": 2.5, "ok": false,
    "at": bson::DateTime::parse_rfc3339_str("2026-12-25T01:02:03Z").unwrap(), "tags": ["a"], "a.b": "dotted" };
    assert_eq!(first, expected);
    assert_eq!(people.count_documents(doc! {}).await.unwrap(), 2);

    // Someone else changes a field that is not edited, or a value of another type is found.
    let rows = editor.rows().await;
    let stale = editor.update(&rows[0], &[("age", Some("43"))]).await;
    let wrong = editor.update(&rows[1], &[("age", Some("many"))]).await;
    assert!(editor.save(&[wrong]).await.unwrap_err().contains("age takes a value of the type int"));
    people.update_one(doc! { "_id": id }, doc! { "$set": { "tags": ["b"] } }).await.unwrap();
    let delete = Change::Delete { row: editor.stored(&rows[1]) };
    let error = editor.save(&[delete.clone(), stale]).await.unwrap_err();
    assert!(error.contains("tags of Row _id = 0707"), "{error}");
    assert_eq!(people.count_documents(doc! {}).await.unwrap(), 2, "the change before the conflict was kept");
    editor.save(&[delete]).await.unwrap();

    // A rule of the collection refuses the second change, and the answer says that the first one stays.
    let ruled = doc! { "create": "ruled", "validator": { "age": { "$lt": 100 } } };
    setup.run_command(ruled).await.unwrap();
    // The text 1 and the number 1 look the same, and only the first documents decide the type of the ids.
    let numbers = (1..=250).map(|number| doc! { "_id": number, "age": number % 9 });
    let numbers = numbers.chain([doc! { "_id": "1", "age": 1 }, doc! { "_id": "x", "age": 1 }]);
    setup.collection("ruled").insert_many(numbers).await.unwrap();
    let editor = Editor::open(&url, "ruled").await;
    let rows = editor.rows().await;
    let one = editor.update(&rows[1], &[("age", Some("50"))]).await;
    let two = editor.update(&rows[2], &[("age", Some("500"))]).await;
    let error = editor.save(&[one, two]).await.unwrap_err();
    assert!(error.contains("_id = 3, with 1 of 2 changes saved before it"), "{error}");
    assert_eq!(editor.rows().await[1][1], some("50"));
    let error = editor.save(&[Change::Delete { row: editor.stored(&rows[0]) }]).await.unwrap_err();
    assert!(error.contains("look the same"), "{error}");
    setup.drop().await.unwrap();
}

/// One value is called NULL, which is not the same as no value.
const CHOICES: [&str; 4] = ["new", "it's paid", "NULL", "done"];

/// `needed` does not accept NULL, `state` does.
async fn enums_offer_their_values(editor: &Editor) {
    let rules = |name: &str| &editor.rules.columns[editor.column(name)];
    for name in ["state", "needed"] {
        assert_eq!(rules(name).choices, CHOICES, "{name}, in the order of the type");
    }
    assert!(rules("state").accepts_null && !rules("needed").accepts_null);
    assert!(rules("id").choices.is_empty());

    for (state, needed) in [(Some("NULL"), "it's paid"), (None, "NULL"), (Some("done"), "new")] {
        let row = editor.rows().await.remove(0);
        let change = editor.update(&row, &[("state", state), ("needed", Some(needed))]).await;
        editor.save(&[change]).await.unwrap();
        let row = editor.rows().await.remove(0);
        assert_eq!(row[editor.column("state")].as_deref(), state);
        assert_eq!(row[editor.column("needed")].as_deref(), Some(needed));
    }
}

#[tokio::test]
async fn postgres_enums_offer_their_values() {
    let Some(url) = postgres_database().await else { return };
    let fixture = "
        CREATE TYPE order_state AS ENUM ('new', 'NULL', 'done');
        ALTER TYPE order_state ADD VALUE 'it''s paid' BEFORE 'NULL';";
    change(&url, fixture).await;
    let fixture = "
        CREATE TABLE enums (id int PRIMARY KEY, state order_state, needed order_state NOT NULL, open boolean);
        INSERT INTO enums VALUES (1, 'new', 'new', true)";
    change(&url, fixture).await;
    let editor = Editor::open(&url, "enums").await;
    assert_eq!(editor.rules.columns[editor.column("open")].choices, ["true", "false"]);
    enums_offer_their_values(&editor).await;
}

#[tokio::test]
async fn mysql_enums_offer_their_values() {
    let Some(url) = mysql_database().await else { return };
    let fixture = "
        CREATE TABLE enums (
            id int PRIMARY KEY,
            state enum('new', 'it''s paid', 'NULL', 'done'),
            needed enum('new', 'it''s paid', 'NULL', 'done') NOT NULL);
        INSERT INTO enums VALUES (1, 'new', 'new')";
    change(&url, fixture).await;
    enums_offer_their_values(&Editor::open(&url, "enums").await).await;
}
