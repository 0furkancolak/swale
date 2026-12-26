//! Runs against real servers that it may write to, `SWALE_TEST_POSTGRES` and `SWALE_TEST_MYSQL`. Copies between
//! the two need both. Backups need tools that fit the server, and `SWALE_TEST_TOOLS` can add a folder with them.

use std::{fmt::Write as _, fs, path::PathBuf, sync::Arc};

use anyhow::Result;
use swale::{
    admin::{self, Step},
    db::{Engine, Server},
    guard::Approval,
    transfer::{
        self,
        backup::{self, Backup, Existing},
        copy::{Source, target_columns},
        file::{Format, Inspection, Progress, inspect},
        kind::type_name,
        load::{Load, Target, TargetColumn},
        run_script::{Script, ScriptProgress},
        tools::{self, Login, Task},
    },
};

const SCHEMA: &str = "swale_transfer_test";

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("swale-transfer-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

async fn connect(engine: Engine) -> Option<Arc<Server>> {
    let variable = if engine == Engine::MySql { "SWALE_TEST_MYSQL" } else { "SWALE_TEST_POSTGRES" };
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    Some(Arc::new(Server::connect(&url, None).await.unwrap()))
}

async fn run_sql(server: &Arc<Server>, statements: &[&str]) {
    let steps: Vec<Step> = statements.iter().map(|sql| Step::quick(*sql).outside_transaction()).collect();
    let approval = Approval::for_test(server, &admin::statements(&steps), None);
    admin::run(server, approval, &steps).await.unwrap();
}

/// Its own schema for each test, because they run at the same time.
async fn fresh_schema(server: &Arc<Server>, test: &str) -> String {
    let schema = format!("{SCHEMA}_{test}");
    let (kind, cascade) =
        if server.engine() == Engine::MySql { ("DATABASE", "") } else { ("SCHEMA", "CASCADE") };
    let drop = format!("DROP {kind} IF EXISTS {schema} {cascade}");
    run_sql(server, &[&drop, &format!("CREATE {kind} {schema}")]).await;
    schema
}

async fn rows(server: &Server, query: &str) -> Vec<Vec<Option<String>>> {
    server.run(query, 100).await.unwrap().rows
}

async fn value(server: &Server, query: &str) -> String {
    rows(server, query).await[0][0].clone().unwrap_or_else(|| "NULL".into())
}

async fn begin(server: &Arc<Server>, target: &Target) -> Result<Load> {
    let statements = target.statements(server.engine())?;
    Load::begin(server, Approval::for_test(server, &statements, None), target.clone()).await
}

fn inspected(path: &std::path::Path) -> Arc<Inspection> {
    Arc::new(inspect(path, Format::detect(path).unwrap(), &Progress::default()).unwrap())
}

fn new_table(engine: Engine, schema: &str, table: &str, file: &Inspection) -> Target {
    let columns = file
        .columns
        .iter()
        .map(|column| TargetColumn { name: column.name.clone(), data_type: type_name(engine, column.kind) });
    Target { schema: schema.into(), table: table.into(), columns: columns.collect(), is_new: true }
}

async fn import(server: &Arc<Server>, target: &Target, file: &Arc<Inspection>) -> Result<Load> {
    let load = begin(server, target).await?;
    let chosen = (0..file.columns.len()).collect();
    transfer::import(load, file.clone(), chosen, Arc::default(), |_| ()).await
}

#[tokio::test]
async fn imports_a_csv_into_a_new_table_and_takes_it_back() {
    let folder = Folder::new("csv");
    let content = "\u{feff}id;Name;price;active;at;note\r\n\
                   1;\"Ay\u{15f}e; \"\"K\"\"\";12.50;true;2026-12-25T10:00:00Z;\"\"\r\n\
                   2;back\\slash\ttab;-3.125;false;2026-12-25 13:30:00+03:00;\r\n";
    let file = inspected(&folder.write("a.csv", content));
    assert_eq!(file.records, 2);
    for engine in [Engine::Postgres, Engine::MySql] {
        let Some(server) = connect(engine).await else { continue };
        let schema = fresh_schema(&server, "csv").await;
        let target = new_table(engine, &schema, "Odd name", &file);
        let quote = if engine == Engine::MySql { '`' } else { '"' };
        let count = format!("SELECT count(*) FROM {schema}.{quote}Odd name{quote}");

        import(&server, &target, &file).await.unwrap().undo().await.unwrap();
        assert!(server.run(&count, 1).await.is_err(), "the table is still there");

        let load = import(&server, &target, &file).await.unwrap();
        assert_eq!((load.accepted, load.refused.len()), (2, 0));
        // Nobody else sees the rows before the decision.
        assert_ne!(
            server.run(&count, 1).await.map(|result| result.rows[0][0].clone()).ok(),
            Some(Some("2".into()))
        );
        assert_eq!(load.keep().await.unwrap(), 2);
        let query = format!(
            "SELECT {quote}Name{quote}, price, note FROM {schema}.{quote}Odd name{quote} ORDER BY id"
        );
        let some = |text: &str| Some(text.to_owned());
        let first = vec![
            some("Ay\u{15f}e; \"K\""),
            some(if engine == Engine::MySql { "12.500" } else { "12.50" }),
            some(""),
        ];
        let second = vec![some("back\\slash\ttab"), some("-3.125"), None];
        assert_eq!(rows(&server, &query).await, [first, second]);
        let hours = if engine == Engine::MySql {
            format!("SELECT GROUP_CONCAT(HOUR(at) ORDER BY id) FROM {schema}.`Odd name`")
        } else {
            format!(
                "SELECT string_agg(extract(hour FROM at AT TIME ZONE 'UTC')::text, ',' ORDER BY id) FROM {schema}.\"Odd name\""
            )
        };
        assert_eq!(value(&server, &hours).await, "10,10");
        // The table exists now, so making it again fails and changes nothing.
        assert!(import(&server, &target, &file).await.is_err());
        assert_eq!(value(&server, &count).await, "2");
    }
}

#[tokio::test]
async fn names_every_refused_row_and_keeps_the_others() {
    let folder = Folder::new("refused");
    let mut content = String::from("id,amount\n");
    for id in 1..=2_000 {
        let amount = if id == 700 { "not a number" } else { "5" };
        // 1500 is there twice.
        writeln!(content, "{},{amount}", if id == 1_501 { 1_500 } else { id }).unwrap();
    }
    content.push_str("9000,1,too many\n9001\n");
    let file = inspected(&folder.write("a.csv", &content));
    for engine in [Engine::Postgres, Engine::MySql] {
        let Some(server) = connect(engine).await else { continue };
        let schema = fresh_schema(&server, "refused").await;
        run_sql(&server, &[&format!("CREATE TABLE {schema}.t (id int PRIMARY KEY, amount int)")]).await;
        let column = |name: &str| TargetColumn { name: name.into(), data_type: "int".into() };
        let target = Target {
            schema: schema.clone(),
            table: "t".into(),
            columns: vec![column("id"), column("amount")],
            is_new: false,
        };
        let load = import(&server, &target, &file).await.unwrap();
        let mut lines: Vec<u64> = load.refused.iter().map(|refused| refused.line).collect();
        lines.sort_unstable();
        assert_eq!(lines, [701, 1_502, 2_002, 2_003], "{:?}", load.refused);
        assert_eq!(load.keep().await.unwrap(), 1_998);
        assert_eq!(value(&server, &format!("SELECT count(*) FROM {schema}.t")).await, "1998");

        let text = format!("id,amount\n{}", "1,x\n".repeat(500));
        let wrong = inspected(&folder.write("wrong.csv", &text));
        let error = import(&server, &target, &wrong).await.map(|_| ()).unwrap_err();
        assert!(
            format!("{error:#}").contains("first 100 rows were all refused, so nothing was kept. Line 2"),
            "{error:#}"
        );
        assert_eq!(value(&server, &format!("SELECT count(*) FROM {schema}.t")).await, "1998");
    }
}

#[tokio::test]
async fn imports_json_with_fields_that_come_late() {
    let folder = Folder::new("json");
    let lines = "{\"id\": 1, \"tags\": {\"a\": [1, 2]}}\n{\"id\": 2, \"big\": 12345678901234567890.12}\n";
    let file = inspected(&folder.write("a.jsonl", lines));
    let names: Vec<_> = file.columns.iter().map(|column| (column.name.as_str(), column.has_null)).collect();
    assert_eq!(names, [("id", false), ("tags", true), ("big", true)]);
    for engine in [Engine::Postgres, Engine::MySql] {
        let Some(server) = connect(engine).await else { continue };
        let schema = fresh_schema(&server, "json").await;
        let target = new_table(engine, &schema, "t", &file);
        import(&server, &target, &file).await.unwrap().keep().await.unwrap();
        let read = rows(&server, &format!("SELECT tags, big FROM {schema}.t ORDER BY id")).await;
        assert_eq!(read[0], [Some("{\"a\": [1, 2]}".to_owned()), None]);
        assert_eq!(read[1], [None, Some("12345678901234567890.12".to_owned())]);
    }
}

#[tokio::test]
async fn copies_between_engines() {
    let Some(postgres) = connect(Engine::Postgres).await else { return };
    let Some(mysql) = connect(Engine::MySql).await else { return };
    let (from, to) = (fresh_schema(&postgres, "copy").await, fresh_schema(&mysql, "copy").await);
    run_sql(
        &postgres,
        &[
            &format!(
                "CREATE TABLE {from}.t (id bigint, ok boolean, amount numeric(12,2), at timestamptz, day date,
                 raw bytea, doc jsonb, tags text[], note text)"
            ),
            &format!(
                "INSERT INTO {from}.t SELECT n, n % 2 = 0, n / 4.0, '2026-12-25 10:00:00+03', '2026-12-25',
                 '\\x00ff'::bytea, '{{\"a\": 1}}', '{{x,y}}', CASE WHEN n > 1 THEN repeat('\u{11f}', 600) END
                 FROM generate_series(1, 12000) n"
            ),
        ],
    )
    .await;
    let source = Source::Table { schema: from.clone(), name: "t".into() };
    let columns = source.columns(&postgres).await.unwrap();
    let target = Target {
        schema: to.clone(),
        table: "t".into(),
        columns: target_columns(Engine::Postgres, Engine::MySql, &columns),
        is_new: true,
    };
    let load = begin(&mysql, &target).await.unwrap();
    let load = transfer::copy_rows(load, postgres.clone(), source, Arc::default(), |_| ()).await.unwrap();
    assert!(load.refused.is_empty(), "{:?}", &load.refused[..1]);
    assert_eq!(load.keep().await.unwrap(), 12_000);
    let check = format!(
        "SELECT count(*), sum(ok), sum(amount), min(at), hex(min(raw)), min(tags), max(char_length(note)) FROM {to}.t"
    );
    let expected = ["12000", "6000", "18001500.00", "2026-12-25 07:00:00.000000", "00FF", "{x,y}", "600"];
    assert_eq!(rows(&mysql, &check).await[0], expected.map(|text| Some(text.to_owned())));

    // And a query back again.
    let source = Source::Query(format!("SELECT id, ok, at, raw, note FROM {to}.t WHERE id <= 10;"));
    let columns = source.columns(&mysql).await.unwrap();
    let target = Target {
        schema: from.clone(),
        table: "back".into(),
        columns: target_columns(Engine::MySql, Engine::Postgres, &columns),
        is_new: true,
    };
    let load = begin(&postgres, &target).await.unwrap();
    let load = transfer::copy_rows(load, mysql, source, Arc::default(), |_| ()).await.unwrap();
    assert!(load.refused.is_empty(), "{:?}", load.refused);
    assert_eq!(load.keep().await.unwrap(), 10);
    let check = format!("SELECT sum(length(raw)), sum(length(note)) FROM {from}.back");
    assert_eq!(rows(&postgres, &check).await[0], ["20", "5400"].map(|text| Some(text.to_owned())));
}

async fn run_file(server: &Arc<Server>, path: PathBuf) -> Result<u64> {
    let script = Script::read(&path, server.engine(), &Progress::default())?;
    let approval = Approval::for_test(server, &script.statements_to_approve(), None);
    script.run(server, approval, &ScriptProgress::default()).await
}

#[tokio::test]
async fn runs_a_file_completely_or_not_at_all() {
    let folder = Folder::new("script");
    if let Some(server) = connect(Engine::Postgres).await {
        let schema = fresh_schema(&server, "script").await;
        let dump = format!(
            "\\restrict abc\n-- a dump\nCREATE TABLE {schema}.t (a int, b text);\n\
             COPY {schema}.t (a, b) FROM stdin;\n1\tone; two\n2\t\\N\n\\.\n\n\
             CREATE FUNCTION {schema}.f() RETURNS int LANGUAGE sql AS $$ SELECT 1; $$;\n\\unrestrict abc\n"
        );
        assert_eq!(run_file(&server, folder.write("dump.sql", &dump)).await.unwrap(), 3);
        assert_eq!(value(&server, &format!("SELECT b FROM {schema}.t WHERE a = 1")).await, "one; two");
        let broken = format!("DELETE FROM {schema}.t;\n\nSELECT * FROM {schema}.missing;");
        let error =
            format!("{:#}", run_file(&server, folder.write("broken.sql", &broken)).await.unwrap_err());
        assert!(error.starts_with("Nothing was changed: The statement at line 3 failed"), "{error}");
        assert_eq!(value(&server, &format!("SELECT count(*) FROM {schema}.t")).await, "2");

        // Saved again between the approval and the run.
        let path = folder.write("changed.sql", &format!("DELETE FROM {schema}.t WHERE a = 1"));
        let script = Script::read(&path, server.engine(), &Progress::default()).unwrap();
        fs::write(&path, format!("DELETE FROM {schema}.t")).unwrap();
        let approval = Approval::for_test(&server, &script.statements_to_approve(), None);
        assert!(script.run(&server, approval, &ScriptProgress::default()).await.is_err());
        assert_eq!(value(&server, &format!("SELECT count(*) FROM {schema}.t")).await, "2");
    }
    if let Some(server) = connect(Engine::MySql).await {
        let schema = fresh_schema(&server, "script").await;
        let script = format!(
            "USE {schema};\nCREATE TABLE t (a int);\nDELIMITER //\n\
             CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a = NEW.a + 1; END//\nDELIMITER ;\n\
             INSERT INTO t VALUES (1);\nINSERT INTO missing VALUES (1);\nDROP TABLE t;\n"
        );
        let error = format!("{:#}", run_file(&server, folder.write("a.sql", &script)).await.unwrap_err());
        assert!(error.starts_with("The 4 statements before it stay: The statement at line 7"), "{error}");
        assert_eq!(value(&server, &format!("SELECT a FROM {schema}.t")).await, "2");
    }
}

#[tokio::test]
async fn backs_up_and_restores() {
    let folder = Folder::new("backup");
    for engine in [Engine::Postgres, Engine::MySql] {
        let Some(everything) = connect(engine).await else { continue };
        // A database of its own, because a backup holds all of it.
        let database = "swale_backup_test";
        run_sql(
            &everything,
            &[&format!("DROP DATABASE IF EXISTS {database}"), &format!("CREATE DATABASE {database}")],
        )
        .await;
        let variable = if engine == Engine::MySql { "SWALE_TEST_MYSQL" } else { "SWALE_TEST_POSTGRES" };
        let mut url = url::Url::parse(&std::env::var(variable).unwrap()).unwrap();
        url.set_path(database);
        let server = Arc::new(Server::connect(url.as_str(), None).await.unwrap());
        let (login, password) = Login::of(&server).await.unwrap();
        let (version, _) = tools::version(&server).await.unwrap();
        let tool = match tools::find_tool(&login, version, Task::BackUp) {
            Ok(tool) => tool,
            Err(missing) => {
                eprintln!("skipped: {missing}");
                continue;
            }
        };
        let schema = if engine == Engine::MySql { database } else { "public" };
        run_sql(
            &server,
            &[
                &format!("CREATE TABLE {schema}.kept (a int)"),
                &format!("INSERT INTO {schema}.kept VALUES (1), (2)"),
            ],
        )
        .await;
        let path = folder.0.join("backup file");
        let progress = Progress::default();
        let size = backup::back_up(&tool, &login, password.as_deref(), &path, &progress).unwrap();
        assert!(size > 100);
        let error =
            backup::back_up(&tool, &login, Some("wrong"), &folder.0.join("b"), &progress).unwrap_err();
        assert!(!error.to_string().contains("wrong"), "{error}");
        assert!(!folder.0.join("b").exists() && !folder.0.join("b.part").exists());
        if engine == Engine::Postgres {
            let tool = tools::find_tool(&login, version, Task::Restore).unwrap();
            run_sql(&server, &[&format!("DELETE FROM {schema}.kept WHERE a = 1")]).await;
            let backup = Backup::open(&path).unwrap();
            let restore = |existing| {
                let statements = backup.statements_to_approve(&login, existing);
                let approval = Approval::for_test(&server, &statements, None);
                backup.restore(&tool, &login, password.as_deref(), existing, approval, &server, &progress)
            };
            let count = format!("SELECT count(*) FROM {schema}.kept");
            assert!(restore(Existing::Keep).is_err());
            assert_eq!(value(&server, &count).await, "1");
            restore(Existing::Replace).unwrap();
            assert_eq!(value(&server, &count).await, "2");
        }
    }
}
