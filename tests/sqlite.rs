//! Needs no server: every test makes its own file.

use std::{collections::HashSet, fs, path::PathBuf, time::Duration};

use rusqlite::Connection;
use swale::{
    connection_url::ConnectionUrl,
    db::{
        MAX_CELL_CHARS, PAGE_ROWS, Position, Relation, RelationKind, Row, Selection, Server, Sort, Table,
        ValueLength, sqlite::Sqlite,
    },
    schema::read_schema,
};

const FIXTURE: &str = r#"
    CREATE TABLE "Odd ""name" (region TEXT, "left" INTEGER, note, PRIMARY KEY (region, "left"));
    WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 450)
        INSERT INTO "Odd ""name"
        SELECT 'O''Brien \ ' || (n % 3), 9007199254740992 + n, CASE WHEN n % 2 = 0 THEN printf('%.2000c', 'ğ') END
        FROM s;
    CREATE TABLE mixed_keys (id PRIMARY KEY);
    INSERT INTO mixed_keys SELECT NULL FROM "Odd ""name" LIMIT 210;
    INSERT INTO mixed_keys SELECT "left" FROM "Odd ""name" LIMIT 150;
    INSERT INTO mixed_keys SELECT 'text ' || "left" FROM "Odd ""name" LIMIT 150;
    INSERT INTO mixed_keys SELECT randomblob(8) FROM "Odd ""name" LIMIT 150;
    INSERT INTO mixed_keys SELECT "left" % 1000 + 0.1 FROM "Odd ""name" LIMIT 150;
    CREATE TABLE by_key (id, rowid TEXT, PRIMARY KEY (id, rowid)) WITHOUT ROWID;
    INSERT INTO by_key SELECT id, 'x' FROM mixed_keys WHERE id IS NOT NULL;
    CREATE TABLE keyless AS SELECT "left" % 7 AS value, "left" AS number FROM "Odd ""name";
    CREATE VIEW small AS SELECT 1.0 AS amount, X'00FF' AS bytes;
    CREATE VIRTUAL TABLE words USING fts5(body);
"#;

struct TestFile {
    folder: PathBuf,
    url: String,
}

impl TestFile {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("swale {name} {}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join(if cfg!(windows) { "ğ 100%#.db" } else { "ğ 100%?#.db" });
        Connection::open(&file).unwrap().execute_batch(FIXTURE).unwrap();
        Self { url: ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(), folder }
    }
}

impl Drop for TestFile {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.folder);
    }
}

async fn read_all(database: &Sqlite, table: &Table, selection: &Selection) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut position = Some(Position::Start);
    while let Some(current) = position {
        let page = database.page(table, selection, &current).await.unwrap();
        assert!(page.rows.len() <= PAGE_ROWS);
        rows.extend(page.rows);
        position = page.next;
    }
    rows
}

fn find(relations: &[Relation], name: &str) -> Relation {
    relations
        .iter()
        .find(|relation| relation.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
        .clone()
}

#[tokio::test]
async fn browses_every_row_once_and_never_writes() {
    let file = TestFile::new("browse");
    let database = Sqlite::connect(&file.url, None).await.unwrap();
    let relations = database.relations().await.unwrap();
    let names: Vec<_> = relations.iter().map(|relation| relation.name.as_str()).collect();
    assert_eq!(names, ["Odd \"name", "by_key", "keyless", "mixed_keys", "small", "words"]);

    let schema = read_schema(&Server::connect(&file.url, None).await.unwrap()).await.unwrap();
    let keyless = schema.tables.iter().find(|table| table.name == "keyless").unwrap();
    assert_eq!(
        keyless.columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(),
        ["value", "number"]
    );

    let odd = database.open_table(find(&relations, "Odd \"name")).await.unwrap();
    assert_eq!(odd.key.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["region", "left"]);
    let rows = read_all(&database, &odd, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450));
    let note = |wanted: &str| rows.iter().find(|row| row[1].as_deref() == Some(wanted)).unwrap()[2].clone();
    assert_eq!(note("9007199254740993"), None);
    assert_eq!(note("9007199254740994").unwrap().chars().count(), MAX_CELL_CHARS + 1);
    let selection = Selection { value_length: ValueLength::Whole, ..Selection::default() };
    let whole = read_all(&database, &odd, &selection).await;
    assert_eq!(whole.len(), 450);
    assert!(
        whole.iter().filter_map(|row| row[2].as_ref()).all(|note| note.chars().count() > MAX_CELL_CHARS + 1)
    );

    // Any kind of value may be a key. NULL may be one more than once, except in a table stored by its key.
    let mixed = database.open_table(find(&relations, "mixed_keys")).await.unwrap();
    let rows = read_all(&database, &mixed, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (810, 601));
    let by_key = database.open_table(find(&relations, "by_key")).await.unwrap();
    let rows = read_all(&database, &by_key, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (600, 600));

    let keyless = database.open_table(find(&relations, "keyless")).await.unwrap();
    for sort in [None, Some(Sort { column: "value".into(), descending: true })] {
        let is_sorted = sort.is_some();
        let selection = Selection { filter: "value < 9 -- a comment".into(), sort, ..Selection::default() };
        let rows = read_all(&database, &keyless, &selection).await;
        assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450));
        assert!(!is_sorted || rows.is_sorted_by(|one, next| one[0] >= next[0]));
    }

    let view = database.open_table(find(&relations, "small")).await.unwrap();
    assert_eq!(view.relation.kind, RelationKind::View);
    let rows = read_all(&database, &view, &Selection::default()).await;
    assert_eq!(rows, vec![vec![Some("1.0".to_owned()), Some("0x00ff".to_owned())]]);

    for write in
        ["DELETE FROM keyless", "DROP TABLE keyless", "PRAGMA user_version = 5; PRAGMA journal_mode = WAL"]
    {
        let error = database.run(write, 1).await.expect_err(write);
        assert!(error.to_string().contains("readonly database"), "{write}: {error}");
    }

    // A table dropped after it was listed says so instead of showing an empty grid.
    let writer =
        Connection::open(fs::read_dir(&file.folder).unwrap().next().unwrap().unwrap().path()).unwrap();
    writer.execute_batch("DROP TABLE keyless").unwrap();
    let error = database.open_table(keyless.relation).await.unwrap_err();
    assert!(error.to_string().contains("no longer exists"), "{error}");
}

#[tokio::test]
async fn runs_typed_statements_and_lists_attached_files() {
    let file = TestFile::new("run");
    let other = TestFile::new("other");
    let database = Sqlite::connect(&file.url, None).await.unwrap();

    let endless =
        "WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s) SELECT n AS id, 2.0 AS price FROM s";
    let result = database.run(&format!("SELECT 1; {endless};"), 20).await.unwrap();
    assert_eq!((result.columns[0].name.as_str(), result.rows.len(), result.is_cut), ("id", 20, true));
    assert_eq!(result.rows[19], [Some("20".to_owned()), Some("2.0".to_owned())]);
    let error = database.run("SELECT nothing_here", 1).await.unwrap_err();
    assert_eq!(error.to_string(), "no such column: nothing_here");

    let count = format!("SELECT count(*) FROM ({endless})");
    let (stopped, cancelled) = tokio::join!(database.run(&count, 1), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        database.cancel().await
    });
    assert_eq!(stopped.unwrap_err().to_string(), "interrupted");
    cancelled.unwrap();

    let other_file = fs::read_dir(&other.folder).unwrap().next().unwrap().unwrap().path();
    database.run(&format!("ATTACH '{}' AS other", other_file.display()), 1).await.unwrap();
    let relations = database.relations().await.unwrap();
    let attached = relations.iter().find(|relation| relation.schema == "other" && relation.name == "keyless");
    let attached = database.open_table(attached.unwrap().clone()).await.unwrap();
    assert_eq!(read_all(&database, &attached, &Selection::default()).await.len(), 450);
    assert!(database.run("DELETE FROM other.keyless", 1).await.is_err());
}

#[tokio::test]
async fn says_why_a_file_does_not_open() {
    let file = TestFile::new("refuse");
    let text_file = file.folder.join("notes.txt");
    fs::write(&text_file, "just some text, longer than the header of a database".repeat(20)).unwrap();
    let url = ConnectionUrl::of_file(&text_file).unwrap().to_url().unwrap();
    let error = Sqlite::connect(&url, None).await.err().unwrap();
    assert_eq!(error.to_string(), "file is not a database");
    let error = Sqlite::connect("sqlite:///nowhere/a.db", None).await.err().unwrap();
    assert_eq!(error.to_string(), "/nowhere/a.db does not exist");
}
