//! Builds databases from designs, reads them back and changes them, on real servers. Each test makes and drops
//! its own database: `SWALE_TEST_POSTGRES`, `SWALE_TEST_MYSQL` (also for MariaDB). SQLite needs no server.
//! Everything is sent the way the window sends it: `cargo test --features driver --test diagram`
#![cfg(feature = "driver")]

use std::sync::Arc;

use anyhow::Result;
use mysql_async::prelude::Queryable as _;
use swale::{
    db::Server,
    diagram::{
        changes::{Answer, Difference, Rename, as_one_text, compare, create_all},
        dbml::{read, write},
        model::{Design, Name, RelationKind},
        read::{Database, as_new_design, read_database},
        sql::Dialect,
    },
    guard::Approval,
};
use tokio_postgres::NoTls;

const SHOP: &str = r#"
Enum order_status {
  open
  paid
  "sent out"
}

Table customers [note: 'People who''s bought'] {
  id bigint [pk, increment]
  email varchar(200) [not null, unique]
  name text
  balance decimal(10, 2) [not null, default: 0]
  is_active boolean [not null, default: true]
  created_at timestamp [not null, default: `now()`]
  nickname varchar(40) [default: 'it\'s me', note: 'What friends say']

  indexes {
    (name, created_at [desc]) [name: 'customers_by_name']
    `lower(email)` [name: 'customers_lower_email']
  }
  checks {
    `balance >= 0`
    `email <> ''` [name: 'email_there']
  }
}

Table profiles {
  customer_id bigint [pk]
  bio text
}

Table orders {
  id bigint [pk, increment]
  customer_id bigint [not null]
  status order_status [not null, default: 'open']
  total numeric(12, 2)
}

Table order_lines {
  order_id bigint
  line integer
  product varchar(80) [not null]
  indexes {
    (order_id, line) [pk]
  }
}

Table tags {
  id integer [pk, increment]
  "select" varchar(20)
}

Ref: customers.id - profiles.customer_id [delete: cascade]
Ref orders_customer: orders.customer_id > customers.id [delete: restrict, update: cascade]
Ref: order_lines.order_id > orders.id [delete: cascade]
Ref: orders.id <> tags.id
"#;

/// The same shop later: a renamed column, a wider one, a narrower one, new things and dropped ones.
fn later_shop() -> String {
    SHOP.replace("''s bought", " bought")
        .replace("  name text\n", "  full_name text [not null]\n  city varchar(80)\n")
        .replace("(name, created_at", "(full_name, created_at")
        .replace("total numeric(12, 2)", "total numeric(14, 2) [default: 5]\n  paid_at timestamp")
        .replace("product varchar(80)", "product varchar(10)")
        .replace("[delete: restrict, update: cascade]", "[delete: cascade]")
        .replace("  paid\n", "  paid\n  refunded\n")
        .replace("  bio text\n", "")
        + "\nTable notes {\n  id integer [pk]\n  customer_id bigint [ref: > customers.id]\n}\n"
}

fn design(text: &str) -> Design {
    let text = text.replace("''s bought", " bought");
    read(&text).unwrap_or_else(|problem| panic!("{problem}")).design
}

fn titles(difference: &Difference) -> Vec<&str> {
    difference.steps.iter().map(|step| step.title.as_str()).collect()
}

async fn builds_and_changes(server: &Arc<Server>, dialect: Dialect) -> Result<()> {
    let run = async |statements: Vec<String>| -> Result<()> {
        let text = as_one_text(&statements, dialect);
        let approval = Approval::for_test(server, std::slice::from_ref(&text), None);
        server.run_and_change(approval, 1).await.map_err(|error| error.context(text))?;
        Ok(())
    };
    // SQLite has no index on an expression that Swale can read back.
    let is_sqlite = dialect == Dialect::Sqlite;
    let without_expression = |text: &str| -> String {
        let has_none = is_sqlite || dialect == Dialect::MariaDb;
        text.lines()
            .filter(|line| !has_none || !line.contains("`lower("))
            .map(|line| format!("{line}\n"))
            .collect()
    };
    let mut first = design(&without_expression(SHOP));
    run(create_all(&first, dialect)?).await?;
    let database = read_database(server).await?;
    assert_eq!(database.dialect, Some(dialect));
    assert_eq!(database.design.tables.len(), 6, "the relation between many made a table");
    let same = compare(&database.design, &first, dialect, &[])?;
    assert!(same.is_empty(), "{:#?}", titles(&same));
    has_the_same_design_as_text(&database, dialect)?;
    let kind = |from: &str| {
        let is_from = |name: &Name| name.name == from;
        database.design.relations.iter().find(|one| is_from(&one.from.table)).map(|one| one.kind)
    };
    assert_eq!(kind("profiles"), Some(RelationKind::OneToOne));
    assert_eq!(kind("orders"), Some(RelationKind::ManyToOne));

    run(vec!["INSERT INTO customers (email, name) VALUES ('a@example.com', 'Ann')".into()]).await?;
    let mut later = design(&without_expression(&later_shop()));
    if is_sqlite {
        // What it can do to a table that exists.
        first.relations.clear();
        later = first.clone();
        later.tables[0].columns.push(swale::diagram::model::Column {
            name: "city".into(),
            data_type: "text".into(),
            ..Default::default()
        });
        let found = compare(&first, &later, dialect, &[])?;
        run(found.sql(&[true])?).await?;
        assert!(read_database(server).await?.design.tables[0].column("city").is_some());
        return Ok(());
    }
    let asked = compare(&database.design, &later, dialect, &[])?;
    let rename =
        Rename::Column { table: Name::plain("customers"), from: "name".into(), to: "full_name".into() };
    assert!(asked.questions.contains(&rename), "{:?}", asked.questions);
    let answers: Vec<_> = asked
        .questions
        .iter()
        .map(|question| Answer { rename: question.clone(), is_same: *question == rename })
        .collect();
    let mut found = compare(&database.design, &later, dialect, &answers)?;
    assert_eq!(found.questions, []);
    let queries = found.empty_value_queries();
    assert_eq!(queries.len(), 1);
    let has_empty = !server.run(&queries[0].1, 1).await?.rows.is_empty();
    found.found_empty_values(queries[0].0, has_empty);
    assert!(!has_empty && found.steps[queries[0].0].is_chosen_at_first());

    let is_chosen: Vec<_> = found.steps.iter().map(|step| step.is_chosen_at_first()).collect();
    let left_out: Vec<_> = found.steps.iter().filter(|step| !step.is_chosen_at_first()).collect();
    let left_out: Vec<_> = left_out.iter().map(|step| step.title.as_str()).collect();
    assert_eq!(left_out.len(), 2, "{left_out:#?}");
    assert!(left_out[0].starts_with("Change order_lines.product from"), "{left_out:#?}");
    assert_eq!(left_out[1], "Drop column profiles.bio");
    run(found.sql(&is_chosen)?).await?;
    let rest = compare(&read_database(server).await?.design, &later, dialect, &[])?;
    assert_eq!(titles(&rest), left_out, "only what was left out is still different");
    run(rest.sql(&[true, true])?).await?;
    let done = compare(&read_database(server).await?.design, &later, dialect, &[])?;
    assert!(done.is_empty(), "{:#?}", titles(&done));

    // Everything goes again, in an order the server accepts.
    let keep_one = design("Table left { id integer [pk] }");
    let emptied = compare(&read_database(server).await?.design, &keep_one, dialect, &[])?;
    run(emptied.sql(&vec![true; emptied.steps.len()])?).await?;
    let names: Vec<_> =
        read_database(server).await?.design.tables.iter().map(|table| table.name.to_string()).collect();
    assert_eq!(names, ["left"]);
    Ok(())
}

/// A design made from a database, written as text and read again, asks for no change.
fn has_the_same_design_as_text(database: &Database, dialect: Dialect) -> Result<()> {
    let text = write(&as_new_design(database));
    let again = read(&text).unwrap_or_else(|problem| panic!("{problem}\n{text}")).design;
    let same = compare(&database.design, &again, dialect, &[])?;
    assert!(same.is_empty(), "{:#?}\n{text}", titles(&same));
    Ok(())
}

#[tokio::test]
async fn postgres_builds_and_changes_what_was_designed() -> Result<()> {
    let Ok(server_url) = std::env::var("SWALE_TEST_POSTGRES") else {
        eprintln!("skipped: SWALE_TEST_POSTGRES is not set");
        return Ok(());
    };
    let (admin, connection) = tokio_postgres::connect(&server_url, NoTls).await?;
    tokio::spawn(connection);
    admin.batch_execute("DROP DATABASE IF EXISTS swale_diagram_test WITH (FORCE)").await?;
    admin.batch_execute("CREATE DATABASE swale_diagram_test").await?;
    let mut url = url::Url::parse(&server_url)?;
    url.set_path("swale_diagram_test");
    let (writer, connection) = tokio_postgres::connect(url.as_str(), NoTls).await?;
    tokio::spawn(connection);
    let server = Arc::new(Server::connect(url.as_str(), None).await?);
    builds_and_changes(&server, Dialect::Postgres).await?;

    // Half a change is no change.
    let text =
        as_one_text(&["CREATE TABLE half (id int)".into(), "DROP TABLE nowhere".into()], Dialect::Postgres);
    let failed = server.run_and_change(Approval::for_test(&server, &[text], None), 1).await;
    assert!(failed.is_err() && read_database(&server).await?.design.tables.len() == 1);

    // What a design cannot say is named and never touched.
    writer
        .batch_execute(
            "CREATE SCHEMA other; CREATE TABLE other.things (id serial PRIMARY KEY, a text, b int);
             CREATE INDEX part ON other.things (a) WHERE b > 1;
             CREATE TABLE other.sums (a int, b int GENERATED ALWAYS AS (a * 2) STORED);",
        )
        .await?;
    let database = read_database(&server).await?;
    assert_eq!(database.notices.len(), 2, "{:?}", database.notices);
    let things = database.design.table(&Name::new("other", "things")).unwrap();
    assert!(things.column("id").unwrap().increments && things.indexes.is_empty());
    let unrelated =
        compare(&database.design, &design("Table left { id integer [pk] }"), Dialect::Postgres, &[])?;
    assert!(unrelated.is_empty(), "other schemas are left alone: {:?}", titles(&unrelated));
    drop(server);
    admin.batch_execute("DROP DATABASE swale_diagram_test WITH (FORCE)").await?;
    Ok(())
}

#[tokio::test]
async fn mysql_builds_and_changes_what_was_designed() -> Result<()> {
    let Ok(server_url) = std::env::var("SWALE_TEST_MYSQL") else {
        eprintln!("skipped: SWALE_TEST_MYSQL is not set");
        return Ok(());
    };
    let is_mariadb = server_url.starts_with("mariadb");
    let dialect = if is_mariadb { Dialect::MariaDb } else { Dialect::MySql };
    let plain_url = server_url.replacen("mariadb://", "mysql://", 1);
    let mut writer = mysql_async::Conn::from_url(&plain_url).await?;
    for statement in ["DROP DATABASE IF EXISTS swale_diagram_test", "CREATE DATABASE swale_diagram_test"] {
        writer.query_drop(statement).await?;
    }
    writer.query_drop("USE swale_diagram_test").await?;
    let mut url = url::Url::parse(&server_url)?;
    url.set_path("swale_diagram_test");
    let server = Arc::new(Server::connect(url.as_str(), None).await?);
    builds_and_changes(&server, dialect).await?;
    writer.query_drop("DROP DATABASE swale_diagram_test").await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_builds_what_was_designed() -> Result<()> {
    let folder = std::env::temp_dir().join(format!("swale-diagram-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let file = folder.join("shop.db");
    // An empty file is an empty database.
    std::fs::write(&file, b"")?;
    let server = Arc::new(
        Server::connect(
            &swale::connection_url::ConnectionUrl::of_file(&file).unwrap().to_url().unwrap(),
            None,
        )
        .await?,
    );
    builds_and_changes(&server, Dialect::Sqlite).await?;
    let text =
        as_one_text(&["CREATE TABLE half (id int)".into(), "DROP TABLE nowhere".into()], Dialect::Sqlite);
    let count = read_database(&server).await?.design.tables.len();
    let failed = server.run_and_change(Approval::for_test(&server, &[text], None), 1).await;
    assert!(failed.is_err() && read_database(&server).await?.design.tables.len() == count);
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
    Ok(())
}
