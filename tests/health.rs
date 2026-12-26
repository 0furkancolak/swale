//! Plants problems in a real database and expects each to be found.
//! `SWALE_TEST_POSTGRES` is a URL that may create databases. Without it the test does nothing.

use anyhow::Result;
use swale::{
    db::Server,
    health::{self, CheckResult},
};
use tokio_postgres::NoTls;

const DATABASE: &str = "swale_health_test";

const PROBLEMS: &str = "
    create table no_key (value text);
    create table author (id integer primary key);
    create table book (id integer primary key, author_id integer references author);
    create table review (id integer primary key, author_id integer, year integer,
                         foreign key (author_id) references author);
    create index review_first on review (year);
    create index review_copy on review (year);
    create index review_author on review (author_id, year);
    alter table review add constraint year_is_sane check (year > 0) not valid;
    create table ticket (id serial primary key);
    select setval('ticket_id_seq', 2000000000);
    create table twin (id integer primary key, code integer);
    insert into twin values (1, 7), (2, 7);
";

fn places<'a>(results: &'a [CheckResult], title: &str) -> Vec<&'a str> {
    let result = results.iter().find(|result| result.check.title == title).expect("the check exists");
    let findings = result.findings.as_ref().expect("the check ran");
    findings.list.iter().map(|finding| finding.place.as_str()).collect()
}

#[tokio::test]
async fn finds_each_planted_problem_and_nothing_in_an_empty_database() -> Result<()> {
    let Ok(server_url) = std::env::var("SWALE_TEST_POSTGRES") else { return Ok(()) };
    let mut url = url::Url::parse(&server_url)?;
    let connect = async |url: &str| -> Result<tokio_postgres::Client> {
        let (client, connection) = tokio_postgres::connect(url, NoTls).await?;
        tokio::spawn(connection);
        Ok(client)
    };
    let admin = connect(&server_url).await?;
    admin.batch_execute(&format!("drop database if exists {DATABASE} with (force)")).await?;
    admin.batch_execute(&format!("create database {DATABASE}")).await?;
    url.set_path(DATABASE);

    let password = url.password().map(str::to_owned);
    let server = Server::connect(url.as_str(), password.as_deref()).await?;
    for result in health::examine(&server).await {
        let findings = result.findings.unwrap_or_else(|error| panic!("{}: {error:#}", result.check.title));
        assert!(findings.list.is_empty(), "{}: {findings:?}", result.check.title);
    }

    let client = connect(url.as_str()).await?;
    client.batch_execute(PROBLEMS).await?;
    let duplicate = client.batch_execute("create unique index concurrently twin_code on twin (code)").await;
    assert!(duplicate.is_err(), "the failed build leaves a broken index");

    let results = health::examine(&server).await;
    assert_eq!(places(&results, "A table has no primary key"), ["public.no_key"]);
    assert_eq!(places(&results, "A foreign key has no index"), ["public.book"]);
    assert_eq!(places(&results, "Two indexes are the same"), ["public.review_copy"]);
    assert_eq!(places(&results, "A constraint was never checked on old rows"), ["public.review"]);
    assert_eq!(places(&results, "A counter is almost full"), ["public.ticket.id"]);
    assert_eq!(places(&results, "An index is broken"), ["public.twin_code"]);

    // The suggested statements have to work as they are.
    for title in ["A foreign key has no index", "Two indexes are the same", "A counter is almost full"] {
        let result = results.iter().find(|result| result.check.title == title).unwrap();
        for finding in &result.findings.as_ref().unwrap().list {
            for statement in finding.fix.as_deref().unwrap().split_inclusive(';') {
                client.batch_execute(statement).await?;
            }
        }
        let after = health::examine(&server).await;
        assert!(places(&after, title).is_empty(), "{title}");
    }

    drop((server, client));
    admin.batch_execute(&format!("drop database {DATABASE} with (force)")).await?;
    Ok(())
}
