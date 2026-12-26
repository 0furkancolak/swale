//! Runs against a real server that it may write to, started with an API key:
//! `SWALE_TEST_QDRANT=qdrant://:test-key@127.0.0.1:56333 cargo test --test qdrant`

use std::collections::HashSet;

use reqwest::{Client, Method};
use serde_json::{Value, json};
use swale::db::{Column, Position, RelationKind, Row, Selection, Table, qdrant::Qdrant, similar};
use url::Url;

const PLAIN: &str = "swale test ğ";
const NAMED: &str = "swale_test_named";
const FAR_POINT: &str = "5c56c793-69f3-4fbf-87e6-c4bf54c28c26";

async fn change(url: &Url, method: Method, collection: &str, rest: &str, body: Value) {
    let mut address = Url::parse(&format!("http://{}", url.socket_addrs(|| None).unwrap()[0])).unwrap();
    address
        .path_segments_mut()
        .unwrap()
        .extend(["collections", collection])
        .extend(rest.split_terminator('/'));
    address.set_query(Some("wait=true"));
    let request =
        Client::new().request(method.clone(), address).header("api-key", url.password().unwrap()).json(&body);
    let answer = request.send().await.unwrap();
    assert!(answer.status().is_success() || method == Method::DELETE, "{}", answer.text().await.unwrap());
}

/// Every point lies a little further around the circle, so the closest ones are the next numbers.
fn on_circle(degrees: f64) -> [f64; 2] {
    [degrees.to_radians().cos(), degrees.to_radians().sin()]
}

async fn fill(url: &Url) {
    let vector = json!({"size": 2, "distance": "Cosine"});
    let mut points: Vec<Value> = (1..=450)
        .map(|n| {
            let city = if n % 2 == 0 { "Berlin" } else { "Ankara" };
            json!({"id": n, "vector": on_circle(f64::from(n) / 5.0), "payload": {"city": city, "n": n}})
        })
        .collect();
    points.push(json!({"id": FAR_POINT, "vector": on_circle(180.0), "payload": {"note": "ğ".repeat(2000)}}));
    change(url, Method::DELETE, PLAIN, "", json!({})).await;
    change(url, Method::PUT, PLAIN, "", json!({"vectors": vector})).await;
    change(url, Method::PUT, PLAIN, "points", json!({"points": points})).await;

    let long = json!({"size": 6, "distance": "Euclid"});
    let multi = json!({"size": 2, "distance": "Dot", "multivector_config": {"comparator": "max_sim"}});
    let settings = json!({"vectors": {"image": long, "parts": multi}, "sparse_vectors": {"words": {}}});
    let first = json!({
        "image": [1, 2, 3, 4, 5, 6],
        // Whole numbers would be read as a sparse vector.
        "parts": [[1.5, 0.5], [0.5, 1.5]],
        "words": {"indices": [3, 7], "values": [0.5, 1.5]},
    });
    let points = json!([
        {"id": 1, "vector": first},
        {"id": 2, "vector": {"image": [9, 9, 9, 9, 9, 9]}},
        {"id": 3, "vector": {"image": [1, 2, 3, 4, 5, 7], "words": {"indices": [7], "values": [1.0]}}},
    ]);
    change(url, Method::DELETE, NAMED, "", json!({})).await;
    change(url, Method::PUT, NAMED, "", settings).await;
    change(url, Method::PUT, NAMED, "points", json!({"points": points})).await;
}

async fn open(server: &Qdrant, name: &str) -> Table {
    let relations = server.relations().await.unwrap();
    server.open_table(relations.into_iter().find(|relation| relation.name == name).unwrap()).await.unwrap()
}

async fn read_all(server: &Qdrant, table: &Table, filter: &str) -> Vec<Row> {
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

fn names(columns: &[Column]) -> Vec<&str> {
    columns.iter().map(|column| column.name.as_str()).collect()
}

fn texts(row: &Row) -> Vec<&str> {
    row.iter().map(|cell| cell.as_deref().unwrap_or("NULL")).collect()
}

/// The second column of a similarity result.
fn ids(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|row| row[1].as_deref().unwrap()).collect()
}

#[tokio::test]
async fn browses_points_and_finds_known_neighbours() {
    let Ok(url) = std::env::var("SWALE_TEST_QDRANT") else {
        eprintln!("skipped: SWALE_TEST_QDRANT is not set");
        return;
    };
    let parsed = Url::parse(&url).unwrap();
    fill(&parsed).await;

    let error = Qdrant::connect(&url, Some("wrong-secret")).await.err().unwrap().to_string();
    assert!(!error.is_empty() && !error.contains("wrong-secret"), "{error}");

    let server = Qdrant::connect(&url, None).await.unwrap();
    let plain = open(&server, PLAIN).await;
    assert_eq!((plain.relation.kind, plain.relation.estimated_rows), (RelationKind::Collection, Some(451)));
    assert_eq!(names(&plain.columns), ["id", "city", "n", "payload", "default vector"]);
    assert!(plain.columns[2].is_numeric && !plain.columns[1].is_numeric);

    let rows = read_all(&server, &plain, "").await;
    let distinct: HashSet<_> = rows.iter().map(|row| row[0].clone()).collect();
    assert_eq!((rows.len(), distinct.len()), (451, 451));
    let first = rows.iter().find(|row| row[0].as_deref() == Some("450")).unwrap();
    assert_eq!(texts(first)[..4], ["450", "Berlin", "450", r#"{"city":"Berlin","n":450}"#]);

    // A filter is Qdrant's own JSON, checked here and explained by the server.
    let berlin = r#"{"must": [{"key": "city", "match": {"value": "Berlin"}}]}"#;
    assert_eq!(read_all(&server, &plain, berlin).await.len(), 225);
    for (filter, reason) in
        [("city = 'Berlin'", "not a JSON object"), (r#"{"bogus": 1}"#, "unknown field `bogus`")]
    {
        let selection = Selection { filter: filter.into(), ..Selection::default() };
        let error = server.page(&plain, &selection, &Position::Start).await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }

    let vector = plain.columns.last().unwrap();
    let nearest = similar::nearest_points(&server, &plain, "1", vector, 3).await.unwrap();
    assert_eq!(names(&nearest.columns), ["score", "id", "city", "n", "payload"]);
    assert_eq!(ids(&nearest.rows), ["2", "3", "4"]);
    let score: f64 = nearest.rows[2][0].as_deref().unwrap().parse().unwrap();
    assert!((score - 0.6_f64.to_radians().cos()).abs() < 1e-6);
    let nearest = similar::nearest_points(&server, &plain, FAR_POINT, vector, 3).await.unwrap();
    assert_eq!(ids(&nearest.rows), ["450", "449", "448"]);
    let error = similar::nearest_points(&server, &plain, "999", vector, 3).await.unwrap_err();
    assert!(error.to_string().contains("No point with id 999"), "{error}");

    let named = open(&server, NAMED).await;
    assert_eq!(names(&named.columns), ["id", "payload", "image", "parts", "words"]);
    let rows = read_all(&server, &named, "").await;
    assert_eq!(texts(&rows[0])[2..], ["[1.0, 2.0, 3.0, 4.0, …] 6 numbers", "not loaded", "[3: 0.5, 7: 1.5]"]);
    assert_eq!(texts(&rows[1])[4], "NULL");
    let nearest = similar::nearest_points(&server, &named, "1", &named.columns[2], 5).await.unwrap();
    assert_eq!(ids(&nearest.rows), ["3", "2"]);
    let nearest = similar::nearest_points(&server, &named, "1", &named.columns[4], 5).await.unwrap();
    assert_eq!(texts(&nearest.rows[0])[..2], ["1.5", "3"]);

    // Typed requests.
    let result = server.run("GET /collections", 100).await.unwrap();
    assert!(result.rows.contains(&vec![Some(NAMED.to_owned())]));
    let result =
        server.run("POST /collections/swale_test_named/points/scroll {\"limit\": 3}", 2).await.unwrap();
    assert_eq!((result.rows.len(), result.is_cut), (2, true));
    let result = server.run("POST /collections/swale_test_named/points/count {}", 2).await.unwrap();
    assert_eq!((names(&result.columns), result.rows), (vec!["count"], vec![vec![Some("3".to_owned())]]));
    let error = server.run("GET /collections/nope", 1).await.unwrap_err();
    assert!(error.to_string().contains("doesn't exist"), "{error}");
    server.run("POST /collections/swale_test_named/points/delete {\"points\": [1]}", 1).await.unwrap_err();
    assert_eq!(read_all(&server, &named, "").await.len(), 3);
}
