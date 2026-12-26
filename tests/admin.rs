//! Runs against real servers that it may write to, `SWALE_TEST_POSTGRES` and `SWALE_TEST_MYSQL`:
//! `SWALE_TEST_POSTGRES=postgres://postgres:test@localhost:55432/postgres cargo test --features driver --test admin`

use std::sync::Arc;

use anyhow::Result;
use swale::{
    admin::{
        self, Step, maintenance,
        objects::{self, Dependents, Kind, Object},
        password,
        rights::{self, Given, ReadOnlyUser, Role, Scope},
    },
    db::{Engine, Server},
    guard::Approval,
};
use url::Url;

async fn connect(variable: &str) -> Option<(Arc<Server>, Url)> {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    Some((Arc::new(Server::connect(&url, None).await.unwrap()), Url::parse(&url).unwrap()))
}

async fn run(server: &Arc<Server>, steps: &[Step]) -> Result<()> {
    let approval = Approval::for_test(server, &admin::statements(steps), None);
    admin::run(server, approval, steps).await
}

async fn run_sql(server: &Arc<Server>, statements: &[&str]) {
    let steps: Vec<Step> = statements.iter().map(|sql| Step::quick(*sql).outside_transaction()).collect();
    run(server, &steps).await.unwrap();
}

async fn value(server: &Server, query: &str) -> String {
    let result = server.run(query, 1).await.unwrap();
    result.rows[0][0].clone().unwrap_or_default()
}

fn object(objects: &[Object], kind: Kind, name: &str) -> Object {
    let found = objects.iter().find(|object| object.kind == kind && object.name == name);
    found.unwrap_or_else(|| panic!("{name} is not in {objects:?}")).clone()
}

async fn login(url: &Url, user: &str, password: &str, database: &str) -> Result<Server> {
    let mut url = url.clone();
    url.set_username(user).unwrap();
    url.set_password(None).unwrap();
    url.set_path(database);
    Server::connect(url.as_str(), Some(password)).await
}

#[tokio::test]
async fn edits_and_drops_postgres_objects() {
    let Some((server, _)) = connect("SWALE_TEST_POSTGRES").await else { return };
    run_sql(
        &server,
        &[
            "DROP SCHEMA IF EXISTS \"Admin's\" CASCADE",
            "CREATE SCHEMA \"Admin's\"",
            "CREATE TABLE \"Admin's\".orders (id int PRIMARY KEY, total numeric)",
            "CREATE VIEW \"Admin's\".big WITH (security_barrier) AS SELECT id FROM \"Admin's\".orders WHERE total > 5",
            "CREATE FUNCTION \"Admin's\".twice(a int, b text) RETURNS int LANGUAGE sql AS 'SELECT a * 2'",
            "CREATE FUNCTION \"Admin's\".touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'",
            "CREATE TRIGGER touched BEFORE UPDATE ON \"Admin's\".orders FOR EACH ROW EXECUTE FUNCTION \"Admin's\".touch()",
            "CREATE SEQUENCE \"Admin's\".numbers",
        ],
    )
    .await;
    let engine = Engine::Postgres;
    let listed = objects::list(&server).await.unwrap();

    let view = object(&listed, Kind::View, "big");
    let text = objects::definition(&server, &view).await.unwrap();
    assert!(text.contains("security_barrier"), "{text}");
    run(&server, &objects::replace(engine, &view, &text.replace("> 5", "> 6")).unwrap()).await.unwrap();
    let text = objects::definition(&server, &view).await.unwrap();
    assert!(text.contains("security_barrier") && text.contains('6'), "{text}");

    let function = object(&listed, Kind::Function, "twice");
    let text = objects::definition(&server, &function).await.unwrap();
    run(&server, &objects::replace(engine, &function, &text.replace("a * 2", "a * 3")).unwrap())
        .await
        .unwrap();
    assert!(objects::definition(&server, &function).await.unwrap().contains("a * 3"));

    // A trigger is dropped and made again. A mistake in the new text has to leave the old one.
    let trigger = object(&listed, Kind::Trigger, "touched");
    let text = objects::definition(&server, &trigger).await.unwrap();
    let broken = objects::replace(engine, &trigger, &text.replace("touch()", "missing()")).unwrap();
    let error = format!("{:#}", run(&server, &broken).await.unwrap_err());
    assert!(error.contains("Step 2 of 2 failed. Nothing was changed"), "{error}");
    assert_eq!(objects::definition(&server, &trigger).await.unwrap(), text);
    run(&server, &objects::replace(engine, &trigger, &text.replace("UPDATE", "INSERT")).unwrap())
        .await
        .unwrap();

    run(&server, &objects::restart_sequence("Admin's", "numbers", 41)).await.unwrap();
    assert_eq!(objects::sequences(&server).await.unwrap()[0].name, "numbers");

    // Something depends on the table, so it stays until the person says otherwise.
    let table = object(&listed, Kind::Table, "orders");
    assert!(run(&server, &objects::drop(engine, &table, Dependents::Refuse)).await.is_err());
    run(&server, &objects::rename(engine, &table, "old orders").unwrap()).await.unwrap();
    let schema = object(&listed, Kind::Schema, "Admin's");
    run(&server, &objects::drop(engine, &schema, Dependents::DropToo)).await.unwrap();
    assert!(!objects::list(&server).await.unwrap().iter().any(|object| object.schema == "Admin's"));

    let database = Object::new(Kind::Database, "", "swale admin \"db");
    let renamed = Object::new(Kind::Database, "", "swale admin 2");
    run(&server, &objects::drop(engine, &renamed, Dependents::Refuse)).await.ok();
    run(&server, &objects::create(engine, &database, "").unwrap()).await.unwrap();
    run(&server, &objects::rename(engine, &database, &renamed.name).unwrap()).await.unwrap();
    run(&server, &objects::drop(engine, &renamed, Dependents::Refuse)).await.unwrap();
}

#[tokio::test]
async fn a_postgres_read_only_user_reads_and_cannot_write() {
    let Some((server, url)) = connect("SWALE_TEST_POSTGRES").await else { return };
    let engine = Engine::Postgres;
    let role = Role::new("swale \"reader", "");
    run_sql(
        &server,
        &[
            "DROP SCHEMA IF EXISTS rights_test CASCADE",
            "DO $$ BEGIN IF EXISTS (SELECT FROM pg_roles WHERE rolname = 'swale \"reader') THEN
                EXECUTE 'DROP OWNED BY \"swale \"\"reader\"'; EXECUTE 'DROP ROLE \"swale \"\"reader\"'; END IF; END $$",
            "CREATE SCHEMA rights_test",
            "CREATE TABLE rights_test.orders AS SELECT 1 AS id",
        ],
    )
    .await;
    let schemas = ["rights_test".to_owned()];
    let owners = rights::table_owners(&server, &schemas).await.unwrap();
    assert!(!owners.is_empty());
    let storage = rights::password_storage(&server).await.unwrap();
    let password = password::generate().unwrap();
    let database = server.current_database().await.unwrap();
    let user = ReadOnlyUser {
        role: &role,
        password: &password,
        database: &database,
        schemas: &schemas,
        owners: &owners,
    };
    run(&server, &rights::create_read_only_user(engine, storage, &user).unwrap()).await.unwrap();
    // Made later, and still readable.
    run_sql(&server, &["CREATE TABLE rights_test.later AS SELECT 7 AS id"]).await;

    let reader = Arc::new(login(&url, "swale%20%22reader", &password, &database).await.unwrap());
    assert_eq!(value(&reader, "SELECT id FROM rights_test.later").await, "7");
    // On a connection that may write, so it is the server that refuses.
    let write = [Step::quick("SET TRANSACTION READ WRITE"), Step::quick("DELETE FROM rights_test.orders")];
    let error = format!("{:#}", run(&reader, &write).await.unwrap_err());
    assert!(error.contains("permission denied"), "{error}");

    let listed = rights::roles(&server).await.unwrap();
    assert!(
        listed.iter().any(|listed| listed.name == role.name && listed.can_login && !listed.is_administrator)
    );
    let given = rights::rights(&server).await.unwrap();
    let has_right = given.rows.iter().any(|row| {
        row[0].as_deref() == Some(role.name.as_str())
            && row[2].as_deref() == Some("rights_test.orders")
            && row[3].as_deref() == Some("SELECT")
    });
    assert!(has_right);

    let table = Scope::Table { schema: "rights_test".into(), name: "orders".into() };
    run(&server, &rights::change_rights(engine, Given::Revoke, &["SELECT"], &table, &role).unwrap())
        .await
        .unwrap();
    assert!(reader.run("SELECT * FROM rights_test.orders", 1).await.is_err());
    let new_password = password::generate().unwrap();
    run(&server, &rights::change_password(engine, &role, storage, &new_password).unwrap()).await.unwrap();
    assert!(login(&url, "swale%20%22reader", &password, &database).await.is_err());
    login(&url, "swale%20%22reader", &new_password, &database).await.unwrap();
}

#[tokio::test]
async fn maintains_tables() {
    for variable in ["SWALE_TEST_POSTGRES", "SWALE_TEST_MYSQL"] {
        let Some((server, _)) = connect(variable).await else { continue };
        let engine = server.engine();
        run_sql(
            &server,
            &[
                match engine {
                    Engine::MySql => "CREATE DATABASE IF NOT EXISTS upkeep",
                    _ => "CREATE SCHEMA IF NOT EXISTS upkeep",
                },
                "DROP TABLE IF EXISTS upkeep.t",
                "CREATE TABLE upkeep.t (id int PRIMARY KEY, a varchar(20))",
                "CREATE INDEX t_a ON upkeep.t (a)",
            ],
        )
        .await;
        let (version, _) = swale::transfer::tools::version(&server).await.unwrap();
        assert!(version >= 8);
        for action in maintenance::Action::all(engine) {
            let steps = maintenance::maintain(engine, version, *action, "upkeep", "t").unwrap();
            run(&server, &steps).await.unwrap_or_else(|error| panic!("{action:?}: {error:#}"));
        }
        let sizes = maintenance::table_sizes(&server).await.unwrap();
        assert!(sizes.rows.iter().any(|row| row[0].as_deref() == Some("upkeep")));
        let indexes = maintenance::index_sizes(&server).await.unwrap();
        assert!(indexes.rows.iter().any(|row| row[2].as_deref() == Some("t_a")));
        assert!(maintenance::settings(&server).await.unwrap().rows.len() > 100);
        if engine == Engine::Postgres {
            run(&server, &maintenance::drop_extension("pg_trgm")).await.ok();
            run(&server, &maintenance::install_extension("pg_trgm")).await.unwrap();
            let extensions = maintenance::extensions(&server).await.unwrap();
            assert!(extensions.iter().any(|one| one.name == "pg_trgm" && one.installed.is_some()));
            run(&server, &maintenance::drop_extension("pg_trgm")).await.unwrap();
        }
    }
}

#[tokio::test]
async fn administers_mysql() {
    let Some((server, url)) = connect("SWALE_TEST_MYSQL").await else { return };
    let engine = Engine::MySql;
    run_sql(
        &server,
        &[
            "DROP DATABASE IF EXISTS admin_test",
            "DROP DATABASE IF EXISTS adminxtest",
            "DROP USER IF EXISTS 'swale''reader'@'%'",
            "CREATE DATABASE adminxtest",
            "CREATE TABLE adminxtest.secret (id int)",
        ],
    )
    .await;
    run(&server, &objects::create(engine, &Object::new(Kind::Database, "", "admin_test"), "").unwrap())
        .await
        .unwrap();
    run_sql(
        &server,
        &[
            "CREATE TABLE admin_test.orders (id int PRIMARY KEY, total int)",
            "INSERT INTO admin_test.orders VALUES (1, 10)",
            "CREATE PROCEDURE admin_test.p() BEGIN SELECT 1; SELECT 2; END",
            "CREATE TRIGGER admin_test.t BEFORE INSERT ON admin_test.orders FOR EACH ROW SET NEW.total = 1",
        ],
    )
    .await;
    let view = Object::new(Kind::View, "admin_test", "v");
    run(&server, &objects::create(engine, &view, "SELECT id FROM admin_test.orders;").unwrap())
        .await
        .unwrap();
    let listed = objects::list(&server).await.unwrap();
    for (kind, name) in [(Kind::View, "v"), (Kind::Procedure, "p"), (Kind::Trigger, "t")] {
        let object = object(&listed, kind, name);
        let text = objects::definition(&server, &object).await.unwrap();
        let steps = objects::replace(engine, &object, &text).unwrap();
        run(&server, &steps).await.unwrap_or_else(|error| panic!("{name}: {error:#}\n{text}"));
        let shown_again = objects::definition(&server, &object).await.unwrap();
        assert_eq!(shown_again, text);
    }

    let role = Role::new("swale'reader", "%");
    let storage = rights::password_storage(&server).await.unwrap();
    let password = password::generate().unwrap();
    let user =
        ReadOnlyUser { role: &role, password: &password, database: "admin_test", schemas: &[], owners: &[] };
    run(&server, &rights::create_read_only_user(engine, storage, &user).unwrap()).await.unwrap();
    let reader = Arc::new(login(&url, "swale'reader", &password, "admin_test").await.unwrap());
    assert_eq!(value(&reader, "SELECT total FROM orders").await, "10");
    // `_` in the name of the database is not a wildcard.
    assert!(reader.run("SELECT * FROM adminxtest.secret", 1).await.is_err());
    let error = format!("{:#}", run(&reader, &[Step::quick("DELETE FROM orders")]).await.unwrap_err());
    assert!(error.contains("denied"), "{error}");
    assert!(rights::roles(&server).await.unwrap().iter().any(|listed| listed.name == role.name));
    assert!(!rights::rights(&server).await.unwrap().rows.is_empty());
    run(&server, &rights::drop_user(engine, &role)).await.unwrap();
}
