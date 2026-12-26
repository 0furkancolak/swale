//! Runs against a real Elasticsearch or OpenSearch server that it may write to:
//! `SWALE_TEST_ELASTICSEARCH=elasticsearch://elastic:test@127.0.0.1:59200 cargo test --test elasticsearch`

use std::collections::HashSet;

use reqwest::{Client, Method};
use serde_json::{Value, json};
use swale::{
    db::{Position, RelationKind, Row, Selection, Table, elasticsearch::Elasticsearch},
    guard::NeedsApproval,
};
use url::Url;

const SHOP: &str = "swale_test_shop";
const LARGE: &str = "swale_test_large";
const STREAM: &str = "swale-test-stream";
const MEGABYTE: usize = 1024 * 1024;

async fn change(url: &Url, method: Method, path: &str, body: String) -> Value {
    let address = format!("http://{}/{path}", url.socket_addrs(|| None).unwrap()[0]);
    let request = Client::new().request(method.clone(), address).basic_auth(url.username(), url.password());
    let request = request.header("content-type", "application/x-ndjson").body(body);
    let answer = request.send().await.unwrap();
    let is_fine = answer.status().is_success() || method == Method::DELETE;
    let answer: Value = answer.json().await.unwrap();
    assert!(is_fine && answer["errors"] != true, "{path}: {answer}");
    answer
}

async fn add(url: &Url, index: &str, documents: impl Iterator<Item = (String, Value)>) {
    let lines: String =
        documents.map(|(id, document)| format!("{}\n{document}\n", json!({"create": {"_id": id}}))).collect();
    change(url, Method::POST, &format!("{index}/_bulk?refresh=true"), lines).await;
}

async fn fill(url: &Url) {
    for index in [SHOP, LARGE] {
        change(url, Method::DELETE, index, String::new()).await;
    }
    change(url, Method::DELETE, &format!("_data_stream/{STREAM}"), String::new()).await;

    // Several shards, so documents share sequence numbers.
    let settings = json!({"settings": {"number_of_shards": 3, "number_of_replicas": 0}, "mappings": {"properties": {
        "city": {"type": "keyword"}, "total": {"type": "double"}, "hidden": {"type": "object", "enabled": false}
    }}});
    change(url, Method::PUT, SHOP, settings.to_string()).await;
    let documents = (1..=450).map(|n| {
        let city = if n % 2 == 0 { "Berlin" } else { "Ankara" };
        let mut document =
            json!({"city": city, "total": n, "customer": {"name": format!("Ayşe {n}")}, "tags": ["a", "b"]});
        if n == 7 {
            document["hidden"] = json!({"note": "ğ".repeat(2000)});
        }
        (n.to_string(), document)
    });
    add(url, SHOP, documents).await;

    let settings = json!({"settings": {"number_of_replicas": 0}, "mappings": {"enabled": false}});
    change(url, Method::PUT, LARGE, settings.to_string()).await;
    for part in 0..7 {
        let documents = (0..10).map(|n| (format!("{part}-{n}"), json!({"text": "x".repeat(MEGABYTE)})));
        add(url, LARGE, documents).await;
    }

    let template = json!({"index_patterns": [STREAM], "data_stream": {}, "priority": 500,
        "template": {"settings": {"number_of_replicas": 0}}});
    change(url, Method::PUT, "_index_template/swale-test", template.to_string()).await;
    for part in ["first", "second"] {
        let documents =
            (0..3).map(|n| (format!("{part}-{n}"), json!({"@timestamp": "2026-01-01T00:00:00Z", "n": n})));
        add(url, STREAM, documents).await;
        change(url, Method::POST, &format!("{STREAM}/_rollover"), String::new()).await;
    }
}

async fn open(server: &Elasticsearch, name: &str) -> Table {
    let relations = server.relations().await.unwrap();
    server.open_table(relations.into_iter().find(|relation| relation.name == name).unwrap()).await.unwrap()
}

async fn read_all(server: &Elasticsearch, table: &Table, filter: &str) -> Vec<Row> {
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

fn distinct_ids(rows: &[Row]) -> usize {
    rows.iter().map(|row| &row[0]).collect::<HashSet<_>>().len()
}

#[tokio::test]
async fn browses_every_document_once_and_never_writes() {
    let Ok(url) = std::env::var("SWALE_TEST_ELASTICSEARCH") else {
        eprintln!("skipped: SWALE_TEST_ELASTICSEARCH is not set");
        return;
    };
    let parsed = Url::parse(&url).unwrap();
    fill(&parsed).await;
    if parsed.password().is_some() {
        let error = Elasticsearch::connect(&url, Some("wrong-secret")).await.err().unwrap().to_string();
        assert!(error.contains("authenticate") && !error.contains("wrong-secret"), "{error}");
    }

    let server = Elasticsearch::connect(&url, None).await.unwrap();
    let relations = server.relations().await.unwrap();
    assert!(relations.iter().all(|relation| !relation.name.starts_with('.')));
    let shop = open(&server, SHOP).await;
    assert_eq!((shop.relation.kind, shop.relation.estimated_rows), (RelationKind::Collection, Some(450)));
    let columns: Vec<_> =
        shop.columns.iter().map(|column| (column.name.as_str(), column.data_type.as_str())).collect();
    assert_eq!(columns[..3], [("_id", "document id"), ("city", "keyword"), ("customer.name", "text")]);
    assert_eq!(columns[3..5], [("tags", "text"), ("total", "double")]);
    assert_eq!(columns.last(), Some(&("_source", "whole document")));
    assert!(shop.columns[4].is_numeric);

    let rows = read_all(&server, &shop, "").await;
    assert_eq!((rows.len(), distinct_ids(&rows)), (450, 450));
    let row = rows.iter().find(|row| row[0].as_deref() == Some("8")).unwrap();
    let texts: Vec<_> = row[1..5].iter().map(|cell| cell.as_deref().unwrap()).collect();
    assert_eq!(texts, ["Berlin", "Ayşe 8", r#"["a","b"]"#, "8"]);

    // A filter is a search text or the server's own JSON, and the server explains what is wrong with it.
    assert_eq!(read_all(&server, &shop, "city:Berlin AND total:>100").await.len(), 175);
    assert_eq!(read_all(&server, &shop, r#"{"term": {"city": "Ankara"}}"#).await.len(), 225);
    assert_eq!(read_all(&server, &shop, r#"{"query": {"range": {"total": {"lte": 3}}}}"#).await.len(), 3);
    for (filter, reason) in
        [("city:(", "Failed to parse query"), (r#"{"bogus": {}}"#, "[bogus]"), ("{a", "JSON")]
    {
        let selection = Selection { filter: filter.into(), ..Selection::default() };
        let error = server.page(&shop, &selection, &Position::Start).await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }

    // 200 documents of a megabyte do not fit in one answer.
    let large = open(&server, LARGE).await;
    let rows = read_all(&server, &large, "").await;
    assert_eq!((rows.len(), distinct_ids(&rows)), (70, 70));

    let stream = open(&server, STREAM).await;
    let rows = read_all(&server, &stream, "").await;
    assert_eq!((rows.len(), distinct_ids(&rows)), (6, 6));

    // Typed requests.
    let result = server.run(&format!("POST /{SHOP}/_search {{\"size\": 5}}"), 3).await.unwrap();
    assert_eq!((result.rows.len(), result.is_cut), (3, true));
    let result = server.run(&format!("POST /{SHOP}/_count"), 3).await.unwrap();
    assert!(
        result
            .columns
            .iter()
            .zip(&result.rows[0])
            .any(|(column, cell)| { column.name == "count" && cell.as_deref() == Some("450") })
    );
    let totals = json!({"size": 0, "aggs": {"sum": {"sum": {"field": "total"}}}});
    let result = server.run(&format!("GET /{SHOP}/_search\n{totals}"), 3).await.unwrap();
    assert_eq!(result.rows, [[Some(r#"{"value":101475.0}"#.to_owned())]]);
    let result = server.run("GET /_cat/indices/swale_test_*?h=index", 9).await.unwrap();
    assert_eq!(result.rows.len(), 2);
    let error = server.run("GET /swale_test_nope", 1).await.unwrap_err();
    assert!(error.to_string().contains("no such index"), "{error}");
    for refused in [format!("POST /{SHOP}/_doc {{\"a\": 1}}"), format!("DELETE /{SHOP}")] {
        assert!(server.run(&refused, 1).await.unwrap_err().is::<NeedsApproval>());
    }
    assert_eq!(read_all(&server, &shop, "").await.len(), 450);

    // An approved request changes the index, and the whole document can be exported.
    #[cfg(feature = "driver")]
    {
        use std::sync::Arc;
        use swale::{db::Server, guard::Approval};
        let server = Arc::new(Server::connect(&url, None).await.unwrap());
        let statement = format!("POST /{SHOP}/_update/7?refresh=true\n{}", json!({"doc": {"city": "Izmir"}}));
        assert!(server.run(&statement, 1).await.unwrap_err().is::<NeedsApproval>());
        let approval = Approval::for_test(&server, &[statement], None);
        server.run_and_change(approval, 1).await.unwrap();
        let whole = Selection {
            filter: "city:Izmir".into(),
            value_length: swale::db::ValueLength::Whole,
            ..Selection::default()
        };
        let page = server.page(&shop, &whole, &Position::Start).await.unwrap();
        let [row] = page.rows.as_slice() else { panic!("{} rows changed", page.rows.len()) };
        assert!(row.last().unwrap().as_ref().unwrap().chars().count() > 2000);
        assert!(matches!(server.access(&shop).await.unwrap(), swale::db::edit::Access::ReadOnly(_)));
    }

    // Cancelling hangs up, and the next request works.
    let selection = Selection::default();
    let (stopped, cancelled) = tokio::join!(server.page(&large, &selection, &Position::Start), async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        server.cancel().await
    });
    cancelled.unwrap();
    assert_eq!(stopped.unwrap_err().to_string(), "Cancelled");
    for index in [SHOP, LARGE] {
        change(&parsed, Method::DELETE, index, String::new()).await;
    }
    change(&parsed, Method::DELETE, &format!("_data_stream/{STREAM}"), String::new()).await;
    change(&parsed, Method::DELETE, "_index_template/swale-test", String::new()).await;
}
