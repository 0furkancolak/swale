//! Runs against a real server that it may write to:
//! `SWALE_TEST_MONGODB=mongodb://root:test@127.0.0.1:57017 cargo test --test mongodb`

use std::{collections::HashSet, time::Duration};

use bson::{Binary, Bson, DateTime, Document, doc, oid::ObjectId, spec::BinarySubtype};
use mongodb::Client;
use swale::{
    connection_url,
    db::{
        MAX_CELL_CHARS, PAGE_ROWS, Position, Relation, RelationKind, Row, Selection, Server, Sort, Table,
        mongodb::MongoDb,
    },
};

const DATABASE: &str = "swale_test";

fn test_url() -> Option<String> {
    let url = std::env::var("SWALE_TEST_MONGODB").ok();
    if url.is_none() {
        eprintln!("skipped: SWALE_TEST_MONGODB is not set");
    }
    url
}

fn with_database(url: &str) -> String {
    format!("{url}/{DATABASE}?authSource=admin")
}

async fn write_fixture(url: &str) -> mongodb::Database {
    let database = Client::with_uri_str(url).await.unwrap().database(DATABASE);
    database.drop().await.unwrap();
    // Ids of every kind, which a plain comparison does not order.
    let mixed_ids = (0..450).map(|number| {
        let id = match number % 3 {
            0 => Bson::Int64(9_007_199_254_740_992 + number),
            1 => Bson::ObjectId(ObjectId::new()),
            _ => Bson::String(format!("O'Brien $x \\ {number}")),
        };
        let mut document = doc! { "_id": id, "number": number, "group": number % 2 };
        if number % 2 == 0 {
            document.insert("note", "ğ".repeat(2000));
        }
        document
    });
    database.collection("mixed ids").insert_many(mixed_ids).await.unwrap();
    // The last field only shows after the documents that decide the columns.
    let mut values: Vec<Document> = (0..300).map(|number| doc! { "_id": number, "name": "a" }).collect();
    values[0].extend(doc! {
        "nested": { "b": [1, 2.5], "a": ObjectId::from_bytes([7; 12]) },
        "at": DateTime::from_millis(0),
        "raw": Binary { subtype: BinarySubtype::Generic, bytes: vec![0, 255] },
        "real": 1.0,
        "none": Bson::Null,
        "yes": true,
    });
    values[299].insert("late", 5);
    database.collection("values").insert_many(values).await.unwrap();
    let on_names = vec![doc! { "$project": { "_id": 0, "number": 1 } }];
    database.create_collection("view").view_on("mixed ids").pipeline(on_names).await.unwrap();
    database.create_collection("empty").await.unwrap();
    database
}

async fn read_all(server: &MongoDb, table: &Table, selection: &Selection) -> Vec<Row> {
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
    relations
        .iter()
        .find(|relation| relation.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
        .clone()
}

fn names(table: &Table) -> Vec<&str> {
    table.columns.iter().map(|column| column.name.as_str()).collect()
}

#[tokio::test]
async fn browses_every_document_once() {
    let Some(url) = test_url() else { return };
    let setup = write_fixture(&url).await;
    let server = MongoDb::connect(&with_database(&url), None).await.unwrap();
    assert_eq!(server.current_database().await.unwrap(), DATABASE);
    assert_eq!(server.databases().await.unwrap(), [DATABASE]);
    let relations = server.relations().await.unwrap();
    let listed: Vec<_> = relations.iter().map(|relation| relation.name.as_str()).collect();
    assert_eq!(listed, ["empty", "mixed ids", "values", "view"]);

    let mixed = server.open_table(find(&relations, "mixed ids")).await.unwrap();
    assert_eq!((mixed.relation.kind, mixed.relation.estimated_rows), (RelationKind::Collection, Some(450)));
    let rows = read_all(&server, &mixed, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450));

    let selection = Selection {
        filter: r#"{"number": {"$gte": 10}}"#.into(),
        sort: Some(Sort { column: "group".into(), descending: true }),
        ..Selection::default()
    };
    let rows = read_all(&server, &mixed, &selection).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (440, 440));
    let place = |name: &str| names(&mixed).iter().position(|column| *column == name).unwrap();
    assert!(rows.is_sorted_by(|one, next| one[place("group")] >= next[place("group")]));
    let longest =
        rows.iter().filter_map(|row| row[place("note")].as_ref()).map(|note| note.chars().count()).max();
    assert_eq!(longest, Some(MAX_CELL_CHARS + 1));

    let values = server.open_table(find(&relations, "values")).await.unwrap();
    let expected_names = ["_id", "name", "nested", "at", "raw", "real", "none", "yes", "(other fields)"];
    assert_eq!(names(&values), expected_names);
    assert!(values.columns[0].is_numeric && values.columns[5].is_numeric && !values.columns[2].is_numeric);
    let rows = read_all(&server, &values, &Selection::default()).await;
    let first: Vec<_> = rows[0].iter().map(Option::as_deref).collect();
    let nested = r#"{"b":[1,2.5],"a":{"$oid":"070707070707070707070707"}}"#;
    let expected = [
        Some("0"),
        Some("a"),
        Some(nested),
        Some("1970-01-01T00:00:00Z"),
        Some("0x00ff"),
        Some("1.0"),
        None,
        Some("true"),
        None,
    ];
    assert_eq!(first, expected);
    assert_eq!(rows[299].last().unwrap().as_deref(), Some(r#"{"late":5}"#));

    let view = server.open_table(find(&relations, "view")).await.unwrap();
    assert_eq!(view.relation.kind, RelationKind::View);
    let rows = read_all(&server, &view, &Selection::default()).await;
    assert_eq!((rows.len(), rows.iter().collect::<HashSet<_>>().len()), (450, 450));
    let empty = server.open_table(find(&relations, "empty")).await.unwrap();
    assert!(read_all(&server, &empty, &Selection::default()).await.is_empty());

    let by_id = Selection {
        filter: r#"{"_id": {"$oid": "070707070707070707070707"}}"#.into(),
        ..Selection::default()
    };
    assert!(read_all(&server, &mixed, &by_id).await.is_empty());
    let broken = Selection { filter: "status = 'paid'".into(), ..Selection::default() };
    let error = server.page(&mixed, &broken, &Position::Start).await.unwrap_err();
    assert!(error.to_string().starts_with("The filter is not a JSON object like"), "{error}");

    setup.collection::<Document>("values").drop().await.unwrap();
    let error = server.open_table(values.relation).await.unwrap_err();
    assert!(error.to_string().contains("no longer exists"), "{error}");
}

#[tokio::test]
async fn runs_commands_that_read_and_stops_them() {
    let Some(url) = test_url() else { return };
    let server = MongoDb::connect(&url, None).await.unwrap();

    let documents = r#"{"aggregate": 1, "pipeline": [
        {"$documents": [{"b": 1, "a": "x"}, {"c": {"$numberDecimal": "1.10"}}, {"b": 3}]}]}"#;
    let result = server.run(documents, 2).await.unwrap();
    let names: Vec<_> = result.columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!((names, result.is_cut), (vec!["b", "a", "c"], true));
    let text = |value: &str| Some(value.to_owned());
    assert_eq!(result.rows, [[text("1"), text("x"), None], [None, None, text("1.10")]]);
    let info = server.run(r#"{"buildInfo": 1}"#, 10).await.unwrap();
    assert_eq!((info.rows.len(), info.columns[0].name.as_str()), (1, "version"));

    let error = server.run(r#"{"drop": "values"}"#, 1).await.unwrap_err();
    assert!(error.to_string().contains("only runs commands that read"), "{error}");
    let error = server.run(r#"{"find": "values", "filter": {"$nothing": 1}}"#, 1).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "unknown top level operator: $nothing. If you have a field name that starts with a '$' symbol, consider using $getField or $setField."
    );

    let slow = r#"{"aggregate": 1, "pipeline": [{"$documents": [{"a": 1}]},
        {"$match": {"$expr": {"$function": {"body": "function() { sleep(20000); return true }", "args": [], "lang": "js"}}}}]}"#;
    let (stopped, cancelled) = tokio::join!(server.run(slow, 1), async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        server.cancel().await
    });
    cancelled.unwrap();
    assert!(stopped.unwrap_err().to_string().contains("interrupted"));
    server.databases().await.unwrap();
}

#[tokio::test]
async fn says_what_the_server_said_when_it_refuses() {
    let Some(url) = test_url() else { return };
    let error = MongoDb::connect(&url, Some("wrong-secret")).await.err().unwrap();
    let error = format!("{error:?}");
    assert!(error.contains("Authentication failed") && !error.contains("wrong-secret"), "{error}");
}

/// A login belongs to one database, and still has to work after switching to another one.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_of_one_database_opens_another() {
    let Some(url) = test_url() else { return };
    let logins = Client::with_uri_str(&url).await.unwrap().database("swale_logins");
    // Fails when an earlier run already made it.
    _ = logins
        .run_command(doc! {
            "createUser": "reader",
            "pwd": "for tests",
            "roles": [{ "role": "readAnyDatabase", "db": "admin" }],
        })
        .await;
    let pasted = url.replace("root:test@", "reader@") + "/swale_logins";
    let mut connection = connection_url::parse(&pasted).unwrap().url;
    for database in ["swale_logins", "admin"] {
        connection.database = database.to_owned();
        let server = Server::connect(&connection.to_url().unwrap(), Some("for tests")).await.unwrap();
        assert_eq!(server.current_database().await.unwrap(), database);
        server.relations().await.unwrap();
    }
    let refused = Server::connect(&connection.to_url().unwrap(), Some("wrong one")).await;
    assert!(!format!("{:#}", refused.err().unwrap()).contains("wrong one"));
}
