//! Compares the guard with real servers. Needs SWALE_GUARD_POSTGRES, SWALE_GUARD_MYSQL or SWALE_GUARD_REDIS with
//! the URL of a server that may be destroyed, and does nothing for the ones that are not set.

use std::sync::Arc;

use swale::{
    db::Server,
    guard::{Approval, NeedsApproval, login},
};

async fn open(variable: &str) -> Option<Arc<Server>> {
    let url = std::env::var(variable).ok()?;
    Some(Arc::new(Server::connect(&url, None).await.unwrap()))
}

async fn change(server: &Arc<Server>, statement: &str, rows: Option<u64>) -> anyhow::Result<Option<u64>> {
    let approval = Approval::for_test(server, &[statement.to_owned()], rows);
    Ok(server.run_and_change(approval, 10).await?.affected_rows)
}

async fn count(server: &Server, table: &str) -> String {
    let result = server.run(&format!("SELECT count(*) FROM {table}"), 1).await.unwrap();
    result.rows[0][0].clone().unwrap()
}

async fn assert_refused(server: &Server, statements: &[&str]) {
    for statement in statements {
        let error = server.run(statement, 1).await.map(drop).expect_err(statement);
        assert!(error.is::<NeedsApproval>(), "{statement}: {error:#}");
    }
}

/// What the shared rules must hold on any SQL server.
async fn check_sql(server: &Arc<Server>) {
    for setup in [
        "DROP TABLE IF EXISTS guarded",
        "CREATE TABLE guarded (id integer primary key, note varchar(50))",
        "INSERT INTO guarded VALUES (1, 'a'), (2, 'b'), (3, 'c')",
    ] {
        change(server, setup, None).await.expect(setup);
    }
    assert_refused(
        server,
        &[
            "DELETE FROM guarded",
            "SELECT 1; DELETE FROM guarded",
            "/* SELECT */ DELETE FROM guarded",
            "DROP TABLE guarded",
            "COMMIT",
        ],
    )
    .await;
    assert_eq!(count(server, "guarded").await, "3");

    // It hits another number of rows than the person saw, so nothing stays.
    change(server, "DELETE FROM guarded WHERE id < 3", Some(1)).await.unwrap_err();
    assert_eq!(count(server, "guarded").await, "3");
    assert_eq!(change(server, "DELETE FROM guarded WHERE id < 3", Some(2)).await.unwrap(), Some(2));
    assert_eq!(count(server, "guarded").await, "1");

    // An approved change does not leave the connection open for writing.
    assert_refused(server, &["DELETE FROM guarded"]).await;
    assert_eq!(login::can_write(server).await, Some(true));
    change(server, "DROP TABLE guarded", None).await.unwrap();
}

#[tokio::test]
async fn postgres_changes_only_what_was_approved() {
    let Some(server) = open("SWALE_GUARD_POSTGRES").await else { return };
    check_sql(&server).await;
    // Where this string ends depends on a setting. For MySQL Swale fixes it, so there it is one string.
    assert_refused(&server, &["SELECT '\\'; DELETE FROM guarded; -- '"]).await;
    // The text looks harmless, so here the read-only session of the server has to stop it.
    change(&server, "CREATE TABLE hidden_write (id integer)", None).await.unwrap();
    change(
        &server,
        "CREATE OR REPLACE FUNCTION public.writes() RETURNS integer LANGUAGE sql \
         AS 'INSERT INTO hidden_write VALUES (1) RETURNING id'",
        None,
    )
    .await
    .unwrap();
    change(&server, "CREATE VIEW harmless AS SELECT writes() AS id", None).await.unwrap();
    let error = format!("{:#}", server.run("SELECT * FROM harmless", 1).await.map(drop).unwrap_err());
    assert!(error.contains("read-only"), "{error}");
    assert_eq!(count(&server, "hidden_write").await, "0");
    for cleaning in ["DROP VIEW harmless", "DROP FUNCTION public.writes()", "DROP TABLE hidden_write"] {
        change(&server, cleaning, None).await.unwrap();
    }
}

#[tokio::test]
async fn mysql_changes_only_what_was_approved() {
    let Some(server) = open("SWALE_GUARD_MYSQL").await else { return };
    check_sql(&server).await;
    assert_refused(&server, &["/*!50000 DELETE FROM guarded */", "SELECT 1 INTO OUTFILE '/tmp/x'"]).await;
}

#[tokio::test]
async fn redis_changes_only_what_was_approved() {
    let Some(server) = open("SWALE_GUARD_REDIS").await else { return };
    change(&server, "SET guarded 1", None).await.unwrap();
    assert_refused(
        &server,
        &["DEL guarded", "FLUSHALL", "EVAL \"redis.call('del','guarded')\" 0", "CONFIG SET save ''"],
    )
    .await;
    assert_eq!(server.run("GET guarded", 1).await.unwrap().rows[0].last().unwrap().as_deref(), Some("1"));
    change(&server, "DEL guarded", None).await.unwrap();
}
