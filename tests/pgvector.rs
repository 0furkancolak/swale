//! Runs against a real server with pgvector that it may write to:
//! `SWALE_TEST_PGVECTOR=postgres://postgres:test@127.0.0.1:55433/postgres cargo test --test pgvector`

use swale::db::{
    Table,
    postgres::Postgres,
    similar::{self, Distance},
};
use tokio_postgres::NoTls;

/// The extension starts in a schema that is not on the search path, like on some hosted servers.
const FIXTURE: &str = r#"
    DROP EXTENSION IF EXISTS vector CASCADE;
    DROP SCHEMA IF EXISTS swale_similar CASCADE;
    CREATE SCHEMA swale_similar;
    CREATE EXTENSION vector SCHEMA swale_similar;
    SET search_path = swale_similar;
    CREATE TABLE "my items" (shop text, n int, "the vector" vector(2), half halfvec(2), PRIMARY KEY (shop, n));
    INSERT INTO "my items" SELECT 'O''Brien', n, v::vector, v::halfvec FROM (VALUES
        (1, '[1,0]'), (2, '[3,0]'), (3, '[1,1]'), (4, '[0,1]'), (5, NULL), (6, '[10,1]')) AS given(n, v);
"#;

async fn open(server: &Postgres) -> Table {
    let relations = server.relations().await.unwrap();
    server
        .open_table(relations.into_iter().find(|relation| relation.name == "my items").unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn finds_known_neighbours() {
    let Ok(url) = std::env::var("SWALE_TEST_PGVECTOR") else {
        eprintln!("skipped: SWALE_TEST_PGVECTOR is not set");
        return;
    };
    let (setup, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(connection);
    setup.batch_execute(FIXTURE).await.unwrap();
    let server = Postgres::connect(&url, None).await.unwrap();

    let key = |n: &str| ["O'Brien".to_owned(), n.to_owned()];
    for vector_type in ["swale_similar.vector(2)", "vector(2)"] {
        let table = open(&server).await;
        let vectors: Vec<_> = table.columns.iter().filter(|column| similar::is_vector(column)).collect();
        assert_eq!(vectors.len(), 2);
        assert_eq!(vectors[0].data_type, vector_type);
        for vector in vectors {
            for (distance, expected) in [
                (Distance::Euclidean, [("3", 1.0), ("4", 2_f64.sqrt()), ("2", 2.0), ("6", 82_f64.sqrt())]),
                (
                    Distance::Cosine,
                    [("2", 0.0), ("6", 1.0 - 10.0 / 101_f64.sqrt()), ("3", 1.0 - 0.5_f64.sqrt()), ("4", 1.0)],
                ),
                (Distance::InnerProduct, [("6", -10.0), ("2", -3.0), ("3", -1.0), ("4", 0.0)]),
            ] {
                let nearest =
                    similar::nearest_rows(&server, &table, &key("1"), vector, distance, 10).await.unwrap();
                assert_eq!(nearest.columns[0].name, "score");
                assert_eq!(nearest.rows.len(), expected.len());
                for (row, (n, score)) in nearest.rows.iter().zip(expected) {
                    assert_eq!(row[2].as_deref(), Some(n), "{distance:?}");
                    let found: f64 = row[0].as_deref().unwrap().parse().unwrap();
                    assert!((found - score).abs() < 1e-5, "{distance:?}: {found} is not {score}");
                }
            }
        }
        // On the second round the type is on the search path and has no schema in its name.
        setup.batch_execute("ALTER EXTENSION vector SET SCHEMA public").await.unwrap();
    }

    let table = open(&server).await;
    let vector = &table.columns[2];
    let nearest =
        similar::nearest_rows(&server, &table, &key("1"), vector, Distance::Cosine, 1).await.unwrap();
    assert_eq!(nearest.rows.len(), 1);
    for (n, reason) in [("5", "has no vector"), ("9", "no longer exists")] {
        let error =
            similar::nearest_rows(&server, &table, &key(n), vector, Distance::Cosine, 1).await.unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
    similar::nearest_rows(&server, &table, &key("1"), &table.columns[1], Distance::Cosine, 1)
        .await
        .unwrap_err();
}
