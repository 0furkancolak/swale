//! How tables and functions are described, against real servers.

use std::time::Duration;

use anyhow::{Context as _, Result};
use swale::db::{
    Relation, Server,
    details::{self, Definition, ObjectKind, Structure, references::list_references},
};
use tokio_postgres::NoTls;

const DATABASE: &str = "swale_details_test";

fn url_of(variable: &str, database: &str) -> Option<String> {
    let Ok(server_url) = std::env::var(variable) else {
        eprintln!("skipped: {variable} is not set");
        return None;
    };
    let mut url = url::Url::parse(&server_url).unwrap();
    url.set_path(database);
    Some(url.into())
}

async fn relation(server: &Server, name: &str) -> Result<Relation> {
    let relations = server.relations().await?;
    relations.into_iter().find(|relation| relation.name == name).with_context(|| format!("no {name}"))
}

async fn describe(server: &Server, name: &str) -> Result<Structure> {
    details::describe_relation(server, &relation(server, name).await?).await
}

/// Each foreign key of the table, such as `sales.people: person -> id`.
async fn links(server: &Server, name: &str) -> Result<Vec<String>> {
    let references = list_references(server, &relation(server, name).await?).await?;
    let lines = references.iter().map(|reference| {
        let columns = reference.columns.iter().map(|column| format!("{} -> {}", column.name, column.target));
        let columns = columns.collect::<Vec<_>>().join(", ");
        format!("{}.{}: {columns}", reference.schema, reference.table)
    });
    Ok(lines.collect())
}

fn names(definitions: &[Definition]) -> Vec<&str> {
    definitions.iter().map(|definition| definition.name.as_str()).collect()
}

async fn run_postgres(url: &str, statements: &str) -> Result<()> {
    // A container that hangs takes the connection and never answers.
    let connecting = tokio_postgres::connect(url, NoTls);
    let (client, connection) = tokio::time::timeout(Duration::from_secs(20), connecting).await??;
    tokio::spawn(connection);
    client.batch_execute(statements).await?;
    Ok(())
}

const POSTGRES_TABLES: &str = r#"
    CREATE SCHEMA sales;
    CREATE TYPE sales.state AS ENUM ('new', 'it''s paid');
    CREATE DOMAIN sales.positive AS int DEFAULT 1 NOT NULL CONSTRAINT above_zero CHECK (VALUE > 0);
    CREATE TYPE sales.address AS (street text, "zip code" varchar(9));
    CREATE SEQUENCE sales.ticket INCREMENT BY 5 START WITH 100 CYCLE;
    CREATE TABLE sales.people (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text COLLATE "C");
    CREATE TABLE sales."Orders" (
        id bigserial PRIMARY KEY,
        person int NOT NULL CONSTRAINT to_person REFERENCES sales.people ON DELETE CASCADE,
        state sales.state NOT NULL DEFAULT 'new',
        amount numeric(10, 2) CONSTRAINT not_negative CHECK (amount >= 0),
        doubled numeric GENERATED ALWAYS AS (amount * 2) STORED
    );
    COMMENT ON TABLE sales."Orders" IS 'What people bought';
    COMMENT ON COLUMN sales."Orders".amount IS 'With tax, it''s final';
    CREATE INDEX by_person ON sales."Orders" (person) WHERE amount > 0;
    CREATE FUNCTION sales.touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
    CREATE FUNCTION sales.total(person int) RETURNS numeric LANGUAGE sql AS 'SELECT 1::numeric';
    CREATE FUNCTION sales.total(person text) RETURNS numeric LANGUAGE sql AS 'SELECT 2::numeric';
    CREATE TRIGGER touched BEFORE UPDATE ON sales."Orders" FOR EACH ROW EXECUTE FUNCTION sales.touch();
    CREATE VIEW sales.big AS SELECT id FROM sales."Orders" WHERE amount > 100;
    CREATE MATERIALIZED VIEW sales.stored AS SELECT id FROM sales."Orders";
    CREATE UNIQUE INDEX stored_id ON sales.stored (id);
    CREATE UNLOGGED TABLE sales.days (day date NOT NULL) PARTITION BY RANGE (day);
"#;

#[tokio::test]
async fn describes_postgres() -> Result<()> {
    let Some(admin) = url_of("SWALE_TEST_POSTGRES", "postgres") else { return Ok(()) };
    let url = url_of("SWALE_TEST_POSTGRES", DATABASE).unwrap();
    // Fails when it is left from an earlier run. Connecting to it then tells whether it is there.
    _ = run_postgres(&admin, &format!("CREATE DATABASE {DATABASE}")).await;
    run_postgres(&url, "DROP SCHEMA IF EXISTS sales CASCADE").await?;
    run_postgres(&url, POSTGRES_TABLES).await?;
    let server = Server::connect(&url, None).await?;

    // The sequence behind an identity column belongs to it, and the one of a serial column is a thing of its own.
    let counts = details::count_objects(&server).await?;
    let counts: Vec<_> = counts.iter().map(|count| (count.kind, count.count)).collect();
    assert_eq!(counts, [(ObjectKind::Function, 3), (ObjectKind::Sequence, 2), (ObjectKind::Type, 3)]);

    let orders = describe(&server, "Orders").await?;
    let amount = orders.columns.iter().find(|column| column.name == "amount").unwrap();
    assert_eq!((amount.data_type.as_str(), amount.is_nullable), ("numeric(10,2)", true));
    assert_eq!(amount.comment, "With tax, it's final");
    assert!(orders.columns[0].is_in_key && !orders.columns[1].is_in_key);
    assert_eq!(
        orders.indexes.iter().map(|index| &index.name).collect::<Vec<_>>(),
        ["Orders_pkey", "by_person"]
    );
    assert_eq!(orders.indexes[1].uses, Some(0));
    assert!(orders.indexes[1].bytes.is_some());
    assert_eq!(names(&orders.constraints), ["Orders_pkey", "not_negative"]);
    assert_eq!(names(&orders.references), ["to_person"]);
    assert_eq!(links(&server, "Orders").await?, ["sales.people: person -> id"]);
    assert!(links(&server, "big").await?.is_empty());
    assert_eq!(names(&orders.triggers), ["touched"]);
    assert_eq!(names(&describe(&server, "people").await?.referenced_by), [r#"sales."Orders""#]);

    // The statements are right when running them makes the same things again.
    let mut statements = String::new();
    for kind in [ObjectKind::Type, ObjectKind::Sequence, ObjectKind::Function] {
        for object in details::list_objects(&server, "sales", kind).await? {
            let statement = details::describe_object(&server, &object).await?.statement;
            statements += &format!("{};\n", statement.trim_end().trim_end_matches(';'));
        }
    }
    let relations = ["people", "Orders", "big", "stored", "days"];
    let mut before = Vec::new();
    for name in relations {
        let statement = describe(&server, name).await?.statement;
        statements += &statement;
        before.push(statement);
    }
    let again = format!("DROP SCHEMA sales CASCADE; CREATE SCHEMA sales; {statements}");
    run_postgres(&url, &again).await.context(statements)?;
    for (name, before) in relations.into_iter().zip(before) {
        assert_eq!(describe(&server, name).await?.statement, before);
    }
    run_postgres(&url, "DROP SCHEMA sales CASCADE").await
}

#[tokio::test]
async fn describes_mysql() -> Result<()> {
    use mysql_async::prelude::Queryable as _;
    let Some(admin) = url_of("SWALE_TEST_MYSQL", "") else { return Ok(()) };
    let mut client = mysql_async::Conn::from_url(&admin).await?;
    for statement in [
        "DROP DATABASE IF EXISTS swale_details_test",
        "CREATE DATABASE swale_details_test",
        "USE swale_details_test",
        "CREATE TABLE people (id int PRIMARY KEY AUTO_INCREMENT, name varchar(20) COMMENT 'Full name')",
        "CREATE TABLE `it's` (a int NOT NULL DEFAULT 3, b int, person int, UNIQUE KEY both_of (a, b),
             CONSTRAINT to_person FOREIGN KEY (person) REFERENCES people (id))",
        "CREATE VIEW named AS SELECT id FROM people",
        "CREATE TRIGGER filled BEFORE INSERT ON people FOR EACH ROW SET NEW.name = 'x'",
        "CREATE PROCEDURE greet() SELECT 'hello'",
        "CREATE FUNCTION greet() RETURNS int DETERMINISTIC RETURN 1",
    ] {
        client.query_drop(statement).await?;
    }
    let server = Server::connect(&url_of("SWALE_TEST_MYSQL", DATABASE).unwrap(), None).await?;
    let counts = details::count_objects(&server).await?;
    assert_eq!((counts.len(), counts[0].count), (1, 2));
    for object in details::list_objects(&server, DATABASE, ObjectKind::Function).await? {
        let statement = details::describe_object(&server, &object).await?.statement;
        assert!(statement.contains(object.id.split(' ').next().unwrap()), "{statement}");
    }
    let people = describe(&server, "people").await?;
    assert_eq!(people.columns[0].default, "auto_increment");
    assert!(people.columns[0].is_in_key);
    assert_eq!(people.columns[1].comment, "Full name");
    assert_eq!(names(&people.referenced_by), ["it's"]);
    assert_eq!(names(&people.triggers), ["filled"]);
    let quoted = describe(&server, "it's").await?;
    assert_eq!(names(&quoted.constraints), ["both_of"]);
    assert_eq!(quoted.references[0].text, "FOREIGN KEY (person) REFERENCES people (id)");
    assert_eq!(links(&server, "it's").await?, ["swale_details_test.people: person -> id"]);
    assert_eq!(quoted.indexes[0].definition, "UNIQUE BTREE (a, b)");
    assert!(quoted.statement.starts_with("CREATE TABLE `it's`"));
    assert!(describe(&server, "named").await?.statement.contains("VIEW"));
    client.query_drop("DROP DATABASE swale_details_test").await?;
    Ok(())
}

#[tokio::test]
async fn describes_clickhouse() -> Result<()> {
    let Some(admin) = url_of("SWALE_TEST_CLICKHOUSE", "") else { return Ok(()) };
    let admin = url::Url::parse(&admin)?;
    let endpoint = format!("http://{}:{}/", admin.host_str().unwrap(), admin.port().unwrap());
    let run = async |statement: &'static str| {
        let request = reqwest::Client::new().post(&endpoint).basic_auth(admin.username(), admin.password());
        anyhow::Ok(request.body(statement).send().await?.error_for_status()?)
    };
    run("DROP DATABASE IF EXISTS swale_details_test").await?;
    run("CREATE DATABASE swale_details_test").await?;
    run("CREATE TABLE swale_details_test.`it's` (id UInt64, note Nullable(String) COMMENT 'Free text',
             day Date DEFAULT today(), INDEX by_note note TYPE bloom_filter GRANULARITY 2)
         ENGINE = MergeTree ORDER BY id")
    .await?;
    let server = Server::connect(&url_of("SWALE_TEST_CLICKHOUSE", DATABASE).unwrap(), None).await?;
    let table = describe(&server, "it's").await?;
    assert!(table.columns[0].is_in_key && !table.columns[0].is_nullable);
    assert!(table.columns[1].is_nullable);
    assert_eq!(table.columns[1].comment, "Free text");
    assert_eq!(table.columns[2].default, "today()");
    assert!(table.indexes[0].definition.contains("bloom_filter"));
    assert!(table.statement.contains("ORDER BY id"), "{}", table.statement);
    run("DROP DATABASE swale_details_test").await?;
    Ok(())
}

#[tokio::test]
async fn describes_sqlite() -> Result<()> {
    let folder = std::env::temp_dir().join(format!("swale-details-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let file = folder.join("shop.db");
    let client = rusqlite::Connection::open(&file)?;
    client.execute_batch(
        "CREATE TABLE people (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE DEFAULT 'none');
         CREATE TABLE \"it's\" (a, b, person REFERENCES people ON DELETE CASCADE, c AS (a + b));
         CREATE TABLE pairs (x, y, PRIMARY KEY (y, x));
         CREATE TABLE both (m, n, p REFERENCES People, FOREIGN KEY (m, n) REFERENCES pairs);
         CREATE INDEX by_a ON \"it's\" (a) WHERE b > 0;
         CREATE TRIGGER cleaned AFTER DELETE ON people BEGIN DELETE FROM \"it's\"; END;
         CREATE VIEW named AS SELECT id FROM people;",
    )?;
    let server = Server::connect(
        url::Url::from_file_path(&file).unwrap().as_str().replacen("file", "sqlite", 1).as_str(),
        None,
    )
    .await?;
    let people = describe(&server, "people").await?;
    assert!(people.columns[0].is_in_key && !people.columns[1].is_nullable);
    assert_eq!(people.columns[1].default, "'none'");
    assert_eq!(people.indexes[0].definition, "UNIQUE (email)");
    assert_eq!(names(&people.referenced_by), ["both", "it's"]);
    assert_eq!(names(&people.triggers), ["cleaned"]);
    let quoted = describe(&server, "it's").await?;
    assert_eq!(quoted.columns.len(), 4);
    assert_eq!(quoted.references[0].text, "FOREIGN KEY (person) REFERENCES people ON DELETE CASCADE");
    // A key that names no columns means the primary key, in the order of that key.
    assert_eq!(links(&server, "both").await?, ["main.people: p -> id", "main.pairs: m -> y, n -> x"]);
    assert!(quoted.statement.contains("CREATE INDEX by_a"), "{}", quoted.statement);
    assert!(describe(&server, "named").await?.statement.starts_with("CREATE VIEW named"));
    // Windows keeps a file that is still open.
    _ = std::fs::remove_dir_all(folder);
    Ok(())
}
