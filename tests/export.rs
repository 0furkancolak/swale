//! The tests with a table only read, from any PostgreSQL server:
//! `SWALE_TEST_POSTGRES=postgres://postgres:test@localhost:55432/shop cargo test --test export`

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Instant,
};

use swale::{
    db::{Column, QueryResult, Relation, RelationKind, Row, Selection, Server, Table},
    export::{Format, Outcome, Progress, Target, export_result, export_table},
};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("swale-export-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn names(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.0).unwrap();
        entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn column(name: &str, is_numeric: bool) -> Column {
    Column { name: name.into(), data_type: String::new(), is_numeric }
}

fn row(values: &[Option<&str>]) -> Row {
    values.iter().map(|value| value.map(str::to_owned)).collect()
}

fn exported(result: &QueryResult, format: Format) -> String {
    let folder = Folder::new(&format!("{format:?}-{}", result.rows.len()));
    let path = folder.file("rows");
    let outcome = export_result(result, Target { path: &path, format }).unwrap();
    assert_eq!(outcome, Outcome::Finished { rows: result.rows.len() as u64 });
    assert_eq!(folder.names(), ["rows"]);
    fs::read_to_string(path).unwrap()
}

fn tricky_result() -> QueryResult {
    QueryResult {
        columns: vec![column("id", true), column("note, \"raw\"", false), column("id", true)],
        rows: vec![
            row(&[Some("12345678901234567890.10"), Some(""), None]),
            row(&[Some("NaN"), Some("say \"hi\",\r\nğ"), Some("-7")]),
            row(&[Some("007"), Some("=1+1"), Some("1")]),
        ],
        is_cut: false,
    }
}

#[test]
fn csv_quotes_only_what_needs_it() {
    let expected = "id,\"note, \"\"raw\"\"\",id\r\n\
        12345678901234567890.10,\"\",\r\n\
        NaN,\"say \"\"hi\"\",\r\nğ\",-7\r\n\
        007,=1+1,1\r\n";
    assert_eq!(exported(&tricky_result(), Format::Csv), expected);
}

#[test]
fn json_keeps_digits_null_and_both_columns_with_one_name() {
    let lines = [
        r#"{"id":12345678901234567890.10,"note, \"raw\"":"","id_2":null}"#,
        r#"{"id":"NaN","note, \"raw\"":"say \"hi\",\r\nğ","id_2":-7}"#,
        r#"{"id":"007","note, \"raw\"":"=1+1","id_2":1}"#,
    ];
    let result = tricky_result();
    assert_eq!(exported(&result, Format::JsonLines), lines.join("\n") + "\n");
    let array = exported(&result, Format::JsonArray);
    assert_eq!(array, format!("[\n{}\n]\n", lines.join(",\n")));
    assert_eq!(serde_json::from_str::<Vec<serde_json::Value>>(&array).unwrap().len(), 3);

    let empty = QueryResult { columns: result.columns, ..QueryResult::default() };
    let array = exported(&empty, Format::JsonArray);
    assert!(serde_json::from_str::<Vec<serde_json::Value>>(&array).unwrap().is_empty());
}

#[test]
fn markdown_stays_one_line_for_each_row() {
    let mut result = tricky_result();
    result.rows.push(row(&[Some("1"), Some("a|b \\ <i>"), None]));
    let expected = "| id | note, \"raw\" | id |\n\
        | ---: | --- | ---: |\n\
        | 12345678901234567890.10 |  | NULL |\n\
        | NaN | say \"hi\",<br>ğ | -7 |\n\
        | 007 | =1+1 | 1 |\n\
        | 1 | a\\|b \\\\ &lt;i> | NULL |\n";
    assert_eq!(exported(&result, Format::Markdown), expected);
}

#[test]
fn excel_gets_numbers_only_where_it_keeps_them() {
    let folder = Folder::new("excel");
    let path = folder.file("rows.xlsx");
    let mut result = tricky_result();
    result.rows.push(row(&[Some("1e400"), Some("<&> _x000D_ \u{1}"), Some("0.5")]));
    // Enough to be written in several pieces.
    let filler = (0..60_000_u64).map(|number| {
        let text = number.wrapping_mul(0x9E37_79B9_7F4A_7C15).to_string();
        row(&[Some("1"), Some(&text), None])
    });
    result.rows.extend(filler);
    export_result(&result, Target { path: &path, format: Format::Excel }).unwrap();

    let unzip = |option: &str, name: &[&str]| {
        let mut command = if cfg!(windows) {
            // It has no unzip, but its tar reads these files, and compares the checksums each time.
            let mut command = std::process::Command::new(r"C:\Windows\System32\tar.exe");
            command.arg("-xOf");
            command
        } else {
            let mut command = std::process::Command::new("unzip");
            command.arg(option);
            command
        };
        let output = command.arg(&path).args(name).output();
        let output = output.unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        String::from_utf8(output.stdout).unwrap()
    };
    // Compares the checksums and the sizes.
    unzip("-tq", &[]);
    let sheet = unzip("-p", &["xl/worksheets/sheet1.xml"]);
    let text = |text: &str| format!(r#"<c t="inlineStr"><is><t xml:space="preserve">{text}</t></is></c>"#);
    let number = |number: &str| format!("<c><v>{number}</v></c>");
    for cells in [
        [text("id"), text("note, \"raw\""), text("id")],
        [text("12345678901234567890.10"), text(""), "<c/>".into()],
        [text("NaN"), text("say \"hi\",_x000D_\nğ"), number("-7")],
        [text("007"), text("=1+1"), number("1")],
        [text("1e400"), text("&lt;&amp;&gt; _x005F_x000D_ _x0001_"), number("0.5")],
    ] {
        let row = format!("<row>{}</row>", cells.concat());
        assert!(sheet.contains(&row), "{row}");
    }
    assert_eq!(sheet.matches("<row>").count(), result.rows.len() + 1);
    assert!(sheet.ends_with("</sheetData></worksheet>"));
}

#[test]
fn excel_refuses_what_it_would_cut() {
    let folder = Folder::new("long");
    let path = folder.file("rows.xlsx");
    let long = "x".repeat(32_768);
    let result =
        QueryResult { columns: vec![column("a", false)], rows: vec![row(&[Some(&long)])], is_cut: false };
    let error = export_result(&result, Target { path: &path, format: Format::Excel }).unwrap_err();
    assert!(error.to_string().contains("CSV"), "{error}");
    assert!(folder.names().is_empty());
}

#[test]
fn a_failure_leaves_no_part_file() {
    let folder = Folder::new("failure");
    // A file cannot replace a folder, so the last step fails.
    let path = folder.file("taken");
    fs::create_dir(&path).unwrap();
    let error = export_result(&tricky_result(), Target { path: &path, format: Format::Csv }).unwrap_err();
    assert!(error.to_string().starts_with("Could not save"), "{error}");
    assert_eq!(folder.names(), ["taken"]);
}

async fn connect() -> Option<Server> {
    let Ok(url) = env::var("SWALE_TEST_POSTGRES") else {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
        return None;
    };
    Some(Server::connect(&url, None).await.unwrap())
}

async fn single_value(server: &Server, query: &str) -> String {
    let result = server.run(query, 1).await.unwrap();
    result.rows[0][0].clone().unwrap()
}

/// The catalog is on every server and has long values.
async fn catalog_table(server: &Server, name: &str) -> Table {
    let id = single_value(server, &format!("SELECT 'pg_catalog.{name}'::regclass::oid")).await;
    let relation = Relation {
        id,
        schema: "pg_catalog".into(),
        name: name.into(),
        kind: RelationKind::Table,
        estimated_rows: None,
    };
    server.open_table(relation).await.unwrap()
}

async fn export_to(path: &Path, server: &Server, table: &Table, is_stopped: bool) -> anyhow::Result<Outcome> {
    let target = Target { path, format: Format::JsonLines };
    let progress = Progress::default();
    if is_stopped {
        progress.stop();
    }
    let outcome = export_table(server, table, &Selection::default(), target, &progress).await;
    if let Ok(Outcome::Finished { rows }) = outcome {
        assert_eq!(progress.rows(), rows);
    }
    outcome
}

#[tokio::test]
async fn writes_every_page_of_a_table() {
    let Some(server) = connect().await else { return };
    let folder = Folder::new("pages");
    let path = folder.file("types.jsonl");
    let table = catalog_table(&server, "pg_type").await;
    let expected: u64 = single_value(&server, "SELECT count(*) FROM pg_type").await.parse().unwrap();
    assert!(expected > 400, "too few rows for several pages");

    let outcome = export_to(&path, &server, &table, false).await.unwrap();
    assert_eq!(outcome, Outcome::Finished { rows: expected });
    let content = fs::read_to_string(&path).unwrap();
    let ids: std::collections::HashSet<String> = content
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["oid"].to_string())
        .collect();
    assert_eq!(ids.len() as u64, expected);
}

#[tokio::test]
async fn stopping_keeps_the_old_file() {
    let Some(server) = connect().await else { return };
    let folder = Folder::new("stopped");
    let path = folder.file("types.jsonl");
    fs::write(&path, "old").unwrap();
    let table = catalog_table(&server, "pg_type").await;
    assert_eq!(export_to(&path, &server, &table, true).await.unwrap(), Outcome::Stopped);
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(folder.names(), ["types.jsonl"]);
}

#[tokio::test]
async fn long_values_are_whole() {
    let Some(server) = connect().await else { return };
    let folder = Folder::new("long");
    let path = folder.file("rules.jsonl");
    let table = catalog_table(&server, "pg_rewrite").await;
    export_to(&path, &server, &table, false).await.unwrap();
    let content = fs::read_to_string(&path).unwrap();
    let characters = content.lines().map(|line| {
        let row = serde_json::from_str::<serde_json::Value>(line).unwrap();
        row["ev_action"].as_str().unwrap().chars().count()
    });
    let expected = single_value(&server, "SELECT sum(length(ev_action::text)) FROM pg_rewrite").await;
    assert_eq!(characters.sum::<usize>().to_string(), expected);
}

/// Run alone under `/usr/bin/time -l` to see the peak memory:
/// `SWALE_TEST_EXPORT_TABLE=orders` with a large table of the public schema.
#[tokio::test]
async fn exports_a_large_table() {
    let Ok(name) = env::var("SWALE_TEST_EXPORT_TABLE") else { return };
    let Some(server) = connect().await else { return };
    let folder = Folder::new("large");
    let relations = server.relations().await.unwrap();
    let relation =
        relations.into_iter().find(|relation| relation.name == name).expect("the table is missing");
    let table = server.open_table(relation).await.unwrap();
    let path = folder.file("large.jsonl");
    let start = Instant::now();
    let outcome = export_to(&path, &server, &table, false).await.unwrap();
    println!("{outcome:?}, {} bytes, {:?}", fs::metadata(path).unwrap().len(), start.elapsed());
}
