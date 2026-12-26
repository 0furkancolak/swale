//! Client certificates and the settings after connecting, against real servers that ask for a certificate:
//! `SWALE_TEST_TLS_POSTGRES`, `SWALE_TEST_TLS_MYSQL`, and `SWALE_TEST_TLS_FOLDER` with `ca.pem`, `client.pem`,
//! `client.key`, `client-old.key` (PKCS#1) and `client.p12` (password "test").
#![cfg(feature = "driver")]

use std::{env, sync::Arc};

use swale::{
    connections::Connection,
    db::Server,
    guard::Approval,
    secrets::{Credentials, Secret},
};

async fn open(url: &str, settings: &str) -> anyhow::Result<Arc<Server>> {
    let connection = Connection {
        session_settings: settings.into(),
        allows_plain_password: true,
        ..Connection::new("Shop".into(), url.into())
    };
    let credentials = Credentials { password: Some(Secret::new("test".into())), options: Vec::new() };
    connection.open_with("", &credentials).await
}

async fn first(server: &Server, query: &str) -> String {
    server.run(query, 10).await.unwrap().rows[0][0].clone().unwrap()
}

#[tokio::test]
async fn postgres_takes_certificates_and_settings() {
    let (Ok(url), Ok(folder)) = (env::var("SWALE_TEST_TLS_POSTGRES"), env::var("SWALE_TEST_TLS_FOLDER"))
    else {
        return;
    };
    let authority = format!("{url}?sslmode=require&sslrootcert={folder}/ca.pem");
    let identity = format!("&sslcert={folder}/client.pem&sslkey={folder}/client.key");
    // Without the authority nobody vouches for the server, and without a certificate it lets nobody in.
    assert!(open(&format!("{url}?sslmode=require{identity}"), "").await.is_err());
    assert!(open(&authority, "").await.is_err());
    let old_key = authority.clone() + &identity.replace("client.key", "client-old.key");
    let error = open(&old_key, "").await.err().unwrap().to_string();
    assert!(error.contains("openssl pkcs8"), "{error}");

    let settings = "SET search_path = 'my shop'; SET app.tenant = '7 a'; SET TIME ZONE 'Asia/Tokyo'";
    let server = open(&(authority + &identity), settings).await.unwrap();
    assert_eq!(first(&server, "SHOW search_path").await, "\"my shop\"");
    assert_eq!(first(&server, "SHOW app.tenant").await, "7 a");
    assert_eq!(first(&server, "SHOW timezone").await, "Asia/Tokyo");
    // In two parts, because Swale refuses every query that names this setting.
    let read_only = "SELECT setting FROM pg_settings WHERE name = 'transaction_read' || '_only'";
    assert_eq!(first(&server, read_only).await, "on");

    // The change means the same table as the query, although it has a connection of its own.
    let change = |text: &str| Approval::for_test(&server, &[text.to_owned()], None);
    server.run_and_change(change("CREATE SCHEMA IF NOT EXISTS \"my shop\""), 1).await.unwrap();
    server.run_and_change(change("DROP TABLE IF EXISTS \"my shop\".orders"), 1).await.unwrap();
    server.run_and_change(change("CREATE TABLE orders (id int)"), 1).await.unwrap();
    assert_eq!(
        first(
            &server,
            "SELECT 'my shop.orders'::text WHERE to_regclass('\"my shop\".orders') = to_regclass('orders')"
        )
        .await,
        "my shop.orders"
    );
}

#[tokio::test]
async fn mysql_takes_certificates_and_settings() {
    let (Ok(url), Ok(folder)) = (env::var("SWALE_TEST_TLS_MYSQL"), env::var("SWALE_TEST_TLS_FOLDER")) else {
        return;
    };
    let authority = format!("{url}?ssl-mode=REQUIRED&ssl-ca={folder}/ca.pem");
    assert!(open(&format!("{url}?ssl-mode=REQUIRED"), "").await.is_err());
    assert!(open(&authority, "").await.is_err());
    let with_identity = format!("{authority}&sslidentity={folder}/client.p12&sslpassword=test");
    let settings = "SET time_zone = '+03:00'; SET @tenant = 'a''b'";
    let server = open(&with_identity, settings).await.unwrap();
    assert_eq!(first(&server, "SELECT @@SESSION.time_zone").await, "+03:00");
    assert_eq!(first(&server, "SELECT @tenant").await, "a'b");
    let read_only = "SELECT variable_value FROM performance_schema.session_variables \
                     WHERE variable_name = concat('transaction_read', '_only')";
    assert_eq!(first(&server, read_only).await, "ON");
}
