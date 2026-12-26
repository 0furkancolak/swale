//! Each test reads one server and skips without its URL. Run with `--features driver`, which can approve:
//! `SWALE_TEST_POSTGRES`, `SWALE_TEST_PGBOUNCER` (transaction mode, `postgres` in admin_users, a pool of 2, and a
//! user `plain` with the same password in neither admin_users nor stats_users), `SWALE_TEST_MYSQL`,
//! `SWALE_TEST_REDIS` and `SWALE_TEST_CLICKHOUSE`.

#![cfg(feature = "driver")]

use std::{future::Future, sync::Arc, time::Duration};

use anyhow::Result;
use swale::{
    activity::{Activity, Ending, Monitor, Session},
    db::Server,
    guard::Approval,
};
use tokio_postgres::NoTls;

/// URLs here carry their password, which the app itself keeps elsewhere.
async fn connect(url: &str) -> Result<Arc<Server>> {
    let password = url::Url::parse(url)?.password().map(str::to_owned);
    Ok(Arc::new(Server::connect(url, password.as_deref()).await?))
}

/// As the person does it, after the dialog.
async fn end(monitor: &Monitor, server: &Arc<Server>, ending: Ending, session: &Session) -> Result<()> {
    let statement = monitor.statement(ending, session).expect("it can be ended");
    monitor.end(ending, session, Approval::for_test(server, &[statement], None)).await
}

async fn client(url: &str, application: &str) -> Result<tokio_postgres::Client> {
    let mut config: tokio_postgres::Config = url.parse()?;
    config.application_name(application);
    let (client, connection) = config.connect(NoTls).await?;
    tokio::spawn(connection);
    Ok(client)
}

/// Another connection needs a moment to get where the test wants it.
async fn read_until(monitor: &Monitor, is_there: impl Fn(&Activity) -> bool) -> Result<Activity> {
    for _ in 0..100 {
        let activity = monitor.read().await?;
        if is_there(&activity) {
            return Ok(activity);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("still not there: {:#?}", monitor.read().await?);
}

fn find(activity: &Activity, is_it: impl Fn(&Session) -> bool) -> Option<Session> {
    activity.sessions.iter().flatten().find(|session| is_it(session)).cloned()
}

async fn wait_for(monitor: &Monitor, is_it: impl Fn(&Session) -> bool) -> Result<Session> {
    let activity = read_until(monitor, |activity| find(activity, &is_it).is_some()).await?;
    Ok(find(&activity, is_it).unwrap())
}

fn figure<'a>(figures: &'a [swale::activity::Figure], label: &str) -> &'a swale::activity::Figure {
    figures.iter().find(|figure| figure.label == label).expect("the figure is shown")
}

fn run_in_background<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::spawn(work)
}

#[tokio::test]
async fn postgres_shows_who_waits_and_ends_only_the_chosen_session() -> Result<()> {
    let Ok(url) = std::env::var("SWALE_TEST_POSTGRES") else { return Ok(()) };
    let server = connect(&url).await?;
    let monitor = Monitor::start(server.clone()).await;

    let holder = client(&url, "swale-holder").await?;
    holder.batch_execute("drop table if exists swale_activity; create table swale_activity (id int)").await?;
    holder.batch_execute("begin; lock table swale_activity").await?;
    let blocked = client(&url, "swale-blocked").await?;
    let blocked = run_in_background(async move {
        let error = blocked.batch_execute("select * from swale_activity").await.unwrap_err();
        (blocked, error)
    });

    let waiting =
        wait_for(&monitor, |session| session.application == "swale-blocked" && session.is_waiting).await?;
    assert_eq!(waiting.state, "waiting for a lock");
    assert_eq!(waiting.query, "select * from swale_activity");
    let activity = monitor.read().await?;
    assert!(figure(&activity.figures, "Waiting for a lock").is_alarming);
    assert!(activity.pooler.is_none() && activity.notes.is_empty(), "{:?}", activity.notes);
    assert!(find(&activity, |session| session.application == "Swale").is_none(), "Swale lists itself");
    let idle = find(&activity, |session| session.application == "swale-holder").unwrap();
    assert_eq!(idle.state, "idle in transaction");
    assert_eq!(waiting.blocked_by, [idle.id.clone()]);

    end(&monitor, &server, Ending::Query, &waiting).await?;
    let (blocked, error) = blocked.await?;
    assert_eq!(error.code().unwrap().code(), "57014");
    let error = end(&monitor, &server, Ending::Query, &waiting).await.unwrap_err();
    assert_eq!(error.to_string(), "That query had already finished");
    blocked.batch_execute("select 1").await?;

    end(&monitor, &server, Ending::Session, &idle).await?;
    assert!(holder.batch_execute("select 1").await.is_err(), "the session is still there");
    let gone = end(&monitor, &server, Ending::Session, &idle).await.unwrap_err();
    assert_eq!(gone.to_string(), "That session had already ended");
    blocked.batch_execute("drop table swale_activity").await?;
    Ok(())
}

#[tokio::test]
async fn postgres_says_when_a_login_may_not_see_others() -> Result<()> {
    let Ok(url) = std::env::var("SWALE_TEST_POSTGRES") else { return Ok(()) };
    let admin = client(&url, "swale-hidden").await?;
    // Another test may create it at the same time.
    _ = admin.batch_execute("create role swale_stranger login password 'test'").await;
    let mut stranger = url::Url::parse(&url)?;
    stranger.set_username("swale_stranger").unwrap();
    stranger.set_password(Some("test")).unwrap();
    let monitor = Monitor::start(connect(stranger.as_str()).await?).await;
    let activity = monitor.read().await?;
    assert!(find(&activity, |session| session.application == "swale-hidden").is_none());
    assert!(activity.notes[0].contains("this login may not see"), "{:?}", activity.notes);
    Ok(())
}

#[tokio::test]
async fn pgbouncer_shows_waiting_clients() -> Result<()> {
    let Ok(url) = std::env::var("SWALE_TEST_PGBOUNCER") else { return Ok(()) };
    let through_pooler = Monitor::start(connect(&url).await?).await;
    let mut console_url = url::Url::parse(&url)?;
    console_url.set_path("pgbouncer");
    let server = connect(console_url.as_str()).await?;
    assert!(server.relations().await?.is_empty());
    let console = Monitor::start(server).await;

    let mut sleepers = Vec::new();
    for _ in 0..4 {
        let sleeper = client(&url, "swale-sleeper").await?;
        sleepers.push(run_in_background(async move { sleeper.batch_execute("select pg_sleep(4)").await }));
    }
    let activity = read_until(&console, |activity| {
        let pools = activity.pooler.iter().flat_map(|pooler| &pooler.pools);
        pools.into_iter().any(|pool| pool.waiting_clients == 2)
    })
    .await?;
    assert!(activity.sessions.is_none());
    let pooler = activity.pooler.unwrap();
    let pool = &pooler.pools[0];
    assert_eq!((pool.active_clients, pool.active_servers, pool.max_servers), (2, 2, Some(2)));
    assert_eq!((pool.database.as_str(), pool.mode.as_str()), ("postgres", "transaction"));
    assert!(figure(&pooler.figures, "Clients waiting").is_alarming);
    for sleeper in sleepers {
        sleeper.await??;
    }

    let activity = through_pooler.read().await?;
    assert!(activity.sessions.is_some() && activity.pooler.is_some());
    Ok(())
}

#[tokio::test]
async fn pgbouncer_says_when_a_login_may_not_read_its_pools() -> Result<()> {
    let Ok(url) = std::env::var("SWALE_TEST_PGBOUNCER") else { return Ok(()) };
    let mut plain = url::Url::parse(&url)?;
    plain.set_username("plain").unwrap();
    let activity = Monitor::start(connect(plain.as_str()).await?).await.read().await?;
    assert!(activity.pooler.is_none());
    assert!(activity.notes.iter().any(|note| note.contains("stats_users")), "{:?}", activity.notes);
    Ok(())
}

#[tokio::test]
async fn mysql_lists_sessions_and_ends_one() -> Result<()> {
    use mysql_async::prelude::Queryable as _;
    let Ok(url) = std::env::var("SWALE_TEST_MYSQL") else { return Ok(()) };
    let server = connect(&url).await?;
    let monitor = Monitor::start(server.clone()).await;
    let mut sleeper = mysql_async::Conn::from_url(&url).await?;
    let id = sleeper.id().to_string();
    let sleeping = run_in_background(async move {
        let slept: Option<i64> = sleeper.query_first("select sleep(60)").await?;
        Ok::<_, mysql_async::Error>((sleeper, slept))
    });

    let session = wait_for(&monitor, |session| session.id == id && !session.is_idle()).await?;
    assert_eq!(session.query, "select sleep(60)");
    end(&monitor, &server, Ending::Query, &session).await?;
    // A stopped sleep answers 1 instead of failing.
    let (mut sleeper, slept) = sleeping.await??;
    assert_eq!(slept, Some(1));
    let session = wait_for(&monitor, |session| session.id == id && session.is_idle()).await?;
    end(&monitor, &server, Ending::Session, &session).await?;
    assert!(sleeper.query_drop("select 1").await.is_err(), "the session is still there");
    assert!(figure(&monitor.read().await?.figures, "Connections").value.contains(" of "));
    Ok(())
}

#[tokio::test]
async fn mysql_shows_who_waits_for_a_locked_row() -> Result<()> {
    use mysql_async::prelude::Queryable as _;
    let Ok(url) = std::env::var("SWALE_TEST_MYSQL") else { return Ok(()) };
    let monitor = Monitor::start(connect(&url).await?).await;
    let mut holder = mysql_async::Conn::from_url(&url).await?;
    holder.query_drop("create table if not exists swale_activity (id int primary key, n int)").await?;
    holder.query_drop("replace into swale_activity values (1, 1)").await?;
    holder.query_drop("begin").await?;
    holder.query_drop("update swale_activity set n = 2 where id = 1").await?;
    let mut waiter = mysql_async::Conn::from_url(&url).await?;
    let id = waiter.id().to_string();
    let waiting =
        run_in_background(
            async move { waiter.query_drop("update swale_activity set n = 3 where id = 1").await },
        );
    let session = wait_for(&monitor, |session| session.id == id && session.is_waiting).await?;
    assert_eq!(session.blocked_by, [holder.id().to_string()]);
    holder.query_drop("rollback").await?;
    waiting.await??;
    holder.query_drop("drop table swale_activity").await?;
    Ok(())
}

#[tokio::test]
async fn redis_lists_blocked_clients() -> Result<()> {
    let Ok(url) = std::env::var("SWALE_TEST_REDIS") else { return Ok(()) };
    let monitor = Monitor::start(connect(&url).await?).await;
    let mut worker = redis::Client::open(url)?.get_multiplexed_async_connection().await?;
    let popping = run_in_background(async move {
        redis::cmd("BLPOP").arg("swale-activity").arg(3).query_async::<redis::Value>(&mut worker).await
    });
    let session = wait_for(&monitor, |session| session.state == "blocked").await?;
    assert_eq!(session.query, "blpop");
    assert!(monitor.statement(Ending::Session, &session).is_none());
    assert_eq!(figure(&monitor.read().await?.figures, "Blocked").value, "1");
    popping.abort();
    Ok(())
}

#[tokio::test]
async fn clickhouse_lists_running_queries() -> Result<()> {
    let Ok(url) = std::env::var("SWALE_TEST_CLICKHOUSE") else { return Ok(()) };
    let server = connect(&url).await?;
    let monitor = Monitor::start(server.clone()).await;
    let slow = connect(&url).await?;
    // The guard holds back a function that it does not know, so this needs an approval.
    let approval = Approval::for_test(&slow, &["select sleep(3)".to_owned()], None);
    let sleeping = run_in_background(async move { slow.run_and_change(approval, 1).await });
    let session = wait_for(&monitor, |session| session.query.starts_with("select sleep(3)")).await?;
    assert_eq!(session.state, "running");
    assert_eq!(figure(&monitor.read().await?.figures, "Running queries").value, "1");
    end(&monitor, &server, Ending::Query, &session).await?;
    assert!(sleeping.await?.is_err(), "the query went on");
    Ok(())
}
