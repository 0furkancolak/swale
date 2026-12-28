#[cfg(unix)]
use std::{fs, io::Write as _, os::unix::net::UnixListener, path::PathBuf};

use super::{
    Found, containers, environment_behind_tunnel, merge,
    programs::{self, Listener},
};
use crate::connections::{Connection, Environment};

/// Answers of real engines, with other names and shorter.
const CONTAINERS: &str = r#"[
    {"Names": ["/shop-rabbitmq-1"], "Image": "rabbitmq:4.2.9-management-alpine",
        "Id": "0a1b", "Command": "secret", "Labels": {"com.docker.compose.project": "shop", "password": "secret"},
        "Ports": [{"IP": "", "PrivatePort": 4369, "Type": "tcp"},
            {"IP": "0.0.0.0", "PrivatePort": 5672, "PublicPort": 42672, "Type": "tcp"},
            {"IP": "0.0.0.0", "PrivatePort": 15672, "PublicPort": 42673, "Type": "tcp"}]},
    {"Id": "2c3d", "Names": ["/shop-postgres-1"], "Image": "postgres:17.11-alpine",
        "Labels": {"com.docker.compose.project": "shop"},
        "Ports": [{"IP": "0.0.0.0", "PrivatePort": 5432, "PublicPort": 42432, "Type": "tcp"},
            {"IP": "::", "PrivatePort": 5432, "PublicPort": 42432, "Type": "tcp"}]},
    {"Names": ["/shop-clickhouse-1"], "Image": "clickhouse/clickhouse-server:25.8.33.6-alpine",
        "Labels": {"com.docker.compose.project": "shop"},
        "Ports": [{"IP": "0.0.0.0", "PrivatePort": 9000, "PublicPort": 42900, "Type": "tcp"},
            {"IP": "0.0.0.0", "PrivatePort": 8123, "PublicPort": 42123, "Type": "tcp"}]},
    {"Names": ["/shop-minio-1"], "Image": "cgr.dev/chainguard/minio@sha256:c93745c56fcc",
        "Labels": {"com.docker.compose.project": "shop"},
        "Ports": [{"IP": "0.0.0.0", "PrivatePort": 9000, "PublicPort": 42901, "Type": "tcp"},
            {"IP": "0.0.0.0", "PrivatePort": 9001, "PublicPort": 42902, "Type": "tcp"}]},
    {"Names": ["/shop-redpanda-1"], "Image": "redpandadata/redpanda:v26.2.5", "Labels": null,
        "Ports": [{"IP": "0.0.0.0", "PrivatePort": 9644, "PublicPort": 42644, "Type": "tcp"},
            {"IP": "", "PrivatePort": 9092, "Type": "tcp"}]}
]"#;

fn from_containers(answer: &str) -> Vec<Found> {
    merge(serde_json::from_str(answer).unwrap(), Vec::new())
}

fn container(image: &str, ports: &str) -> Option<Found> {
    from_containers(&format!(r#"[{{"Names": ["/one"], "Image": "{image}", "Ports": [{ports}]}}]"#)).pop()
}

fn published(inner: u16, outer: u16) -> String {
    format!(r#"{{"IP": "127.0.0.1", "PrivatePort": {inner}, "PublicPort": {outer}, "Type": "tcp"}}"#)
}

fn listener(program: &str, process: u32, port: u16) -> Listener {
    Listener { program: program.to_owned(), process, port }
}

fn label_and_port(found: &Found) -> (String, u16) {
    (found.product_label(), found.port)
}

#[test]
fn only_the_databases_of_a_project_are_listed_and_each_once() {
    let found = from_containers(CONTAINERS);
    let shown: Vec<_> = found.iter().map(label_and_port).collect();
    // The port of ClickHouse for HTTP, which is the one our driver speaks.
    assert_eq!(shown, [("ClickHouse 25.8.33.6".into(), 42123), ("PostgreSQL 17.11".into(), 42432)]);
    assert_eq!(found[1].name, "shop-postgres-1");
    assert_eq!(found[1].project.as_deref(), Some("shop"));
    assert_eq!(found[1].url().to_url().unwrap(), "postgres://postgres@localhost:42432");
    let read: Vec<containers::Container> = serde_json::from_str(CONTAINERS).unwrap();
    assert!(!format!("{read:?}").contains("secret"), "more was read than needed");
}

#[test]
fn the_image_or_the_inner_port_tells_the_product() {
    let label = |image: &str, inner: u16| {
        container(image, &published(inner, 50000)).map(|found| found.product_label())
    };
    assert_eq!(
        label("registry.example:5000/library/postgres:16.2@sha256:0a1b", 5432).unwrap(),
        "PostgreSQL 16.2"
    );
    assert_eq!(label("registry.example:5000/mysql", 3306).unwrap(), "MySQL");
    assert_eq!(label("pgvector/pgvector:0.8.0-pg17", 5432).unwrap(), "PostgreSQL 17");
    assert_eq!(label("cockroachdb/cockroach:latest-v25.4", 26257).unwrap(), "CockroachDB 25.4");
    assert_eq!(label("mcr.microsoft.com/mssql/server:2022-latest", 1433).unwrap(), "SQL Server 2022");
    assert_eq!(label("mariadb:latest", 3307).unwrap(), "MariaDB");
    assert_eq!(label("sha256:858f009f9709", 6379).unwrap(), "Probably Redis");
    assert_eq!(label("sha256:858f009f9709", 9000), None);
    assert_eq!(label("prometheuscommunity/postgres-exporter:v0.17", 9187), None);
    // Only its other language is published.
    assert_eq!(label("clickhouse/clickhouse-server:25.8", 9000), None);
}

#[test]
fn a_port_that_this_mac_cannot_reach_is_left_out() {
    assert_eq!(container("postgres:17", r#"{"PrivatePort": 5432, "Type": "tcp"}"#), None);
    let elsewhere = r#"{"IP": "192.168.1.20", "PrivatePort": 5432, "PublicPort": 5432, "Type": "tcp"}"#;
    assert_eq!(container("postgres:17", elsewhere), None);
    let nothing = r#"[{"Names": null, "Image": "postgres", "Ports": null, "Labels": null}]"#;
    assert_eq!(from_containers(nothing), []);
}

#[test]
fn programs_are_found_by_name_and_then_by_port() {
    let list = "Active Internet connections (including servers)
Proto Recv-Q Send-Q  Local Address  Foreign Address  (state)  rxbytes txbytes rhiwat shiwat process:pid state
tcp4 0 0 *.42432          *.*  LISTEN 0 0 131072 131072 OrbStack Helper:6634 00100 00000006
tcp6 0 0 ::1.5433         *.*  LISTEN 0 0 131072 131072 postgres:71 00100 00000006
tcp4 0 0 127.0.0.1.5433   *.*  LISTEN 0 0 131072 131072 postgres:71 00100 00000006
tcp4 0 0 192.168.1.20.27017 *.* LISTEN 0 0 131072 131072 mongod:72 00100 00000006
tcp4 0 0 127.0.0.1.5000   127.0.0.1.6379 ESTABLISHED 0 0 131072 131072 redis-server:73 00100 00000006
tcp4 0 0 127.0.0.1.6379   *.*  LISTEN 0 0 131072 131072 Some Program:74 00100 00000006";
    let listeners = programs::read_list(list);
    assert_eq!(listeners[0], listener("OrbStack Helper", 6634, 42432));
    let found = merge(Vec::new(), listeners);
    let shown: Vec<_> = found.iter().map(label_and_port).collect();
    assert_eq!(shown, [("PostgreSQL".into(), 5433), ("Probably Redis".into(), 6379)]);

    let several =
        [("clickhouse", 1, 9000), ("clickhouse", 1, 8123), ("mysqld", 2, 33060), ("mysqld", 2, 3307)];
    let several = several.map(|(program, process, port)| listener(program, process, port));
    let ports: Vec<u16> = merge(Vec::new(), several.into()).iter().map(|found| found.port).collect();
    assert_eq!(ports, [8123, 3307]);
    // Nothing says which of the two it is.
    let unclear = vec![listener("clickhouse", 1, 9100), listener("clickhouse", 1, 8124)];
    assert_eq!(merge(Vec::new(), unclear), []);
}

#[test]
fn a_port_of_a_container_is_not_listed_again_for_the_program_that_forwards_it() {
    let containers = serde_json::from_str(CONTAINERS).unwrap();
    let forwarding = vec![listener("ssh", 5, 42432), listener("ssh", 5, 42672)];
    assert_eq!(merge(containers, forwarding).len(), 2);
}

#[test]
fn a_tunnel_is_never_taken_for_development() {
    let found = merge(Vec::new(), vec![listener("ssh", 5, 5432), listener("ssh", 5, 15432)]);
    let [tunnel] = &found[..] else { panic!("{found:?}") };
    assert!(tunnel.is_tunnel && tunnel.is_guess);
    let url = tunnel.url().to_url().unwrap();
    assert_eq!(environment_behind_tunnel("Shop", &url), None);
    assert_eq!(environment_behind_tunnel("Shop prod", &url), Some(Environment::Production));
}

#[test]
fn a_port_is_only_trusted_when_a_known_program_that_is_no_tunnel_listens() {
    let ports =
        [listener("postgres", 1, 5432), listener("ssh", 2, 5433), listener("OrbStack Helper", 3, 5434)];
    assert!(programs::is_no_tunnel(&ports, 5432) && programs::is_no_tunnel(&ports, 5434));
    assert!(!programs::is_no_tunnel(&ports, 5433) && !programs::is_no_tunnel(&ports, 5435));
    // The tunnel may listen on one address and a server on the other.
    let both = [listener("postgres", 1, 5432), listener("kubectl", 2, 5432)];
    assert!(!programs::is_no_tunnel(&both, 5432));

    let port = |url: &str| Connection::new("Shop".into(), url.into()).port_on_this_computer();
    assert_eq!(port("postgres://me@localhost/shop"), Some(5432));
    assert_eq!(port("mysql://me@127.0.0.1:3307/shop"), Some(3307));
    assert_eq!(port("postgres://me@db.example/shop"), None);
    assert_eq!(port("sqlite:///tmp/shop.db"), None);
}

#[test]
fn a_saved_connection_counts_whatever_it_calls_this_mac() {
    let found = container("postgres:17", &published(5432, 5432)).unwrap();
    let saved = |url: &str| found.saved_in(&[Connection::new("Mine".into(), url.into())]).is_some();
    assert!(saved("postgres://me@localhost/shop") && saved("postgres://127.0.0.1:5432"));
    assert!(saved("postgres://[::1]:5432/other"));
    assert!(!saved("postgres://localhost:5433") && !saved("postgres://db.example:5432"));
}

/// Gives back the request.
#[cfg(unix)]
fn answer_once(engine: &UnixListener, answer: &'static str) -> std::thread::JoinHandle<String> {
    let engine = engine.try_clone().unwrap();
    std::thread::spawn(move || {
        let (mut client, _) = engine.accept().unwrap();
        let mut request = [0; 1024];
        let length = std::io::Read::read(&mut client, &mut request).unwrap();
        let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\n";
        write!(client, "{head}Content-Length: {}\r\n\r\n{answer}", answer.len()).unwrap();
        String::from_utf8_lossy(&request[..length]).into_owned()
    })
}

#[cfg(unix)]
#[tokio::test]
async fn an_engine_is_asked_over_its_socket_and_a_missing_one_gives_an_error() {
    let folder = std::env::temp_dir().join(format!("swale-dock-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let socket: PathBuf = folder.join("docker.sock");
    assert!(containers::ask(socket.clone()).await.is_err());

    let engine = UnixListener::bind(&socket).unwrap();
    let answering = answer_once(&engine, CONTAINERS);
    let listed = merge(containers::ask(socket).await.unwrap(), Vec::new());
    assert_eq!(listed.len(), 2);
    assert!(answering.join().unwrap().starts_with("GET /containers/json HTTP/1.1\r\n"));

    // The details come from the engine that listed the container.
    let postgres = &listed[1];
    let container = postgres.container.as_ref().unwrap();
    let details = r#"{"Args": ["postgres"], "Config": {"Env": ["POSTGRES_PASSWORD=pw"]}}"#;
    let answering = answer_once(&engine, details);
    let started_with = containers::started_with(container).await.unwrap();
    assert_eq!(started_with.ways(postgres.product).len(), 1);
    assert!(answering.join().unwrap().starts_with("GET /containers/2c3d/json HTTP/1.1\r\n"));
    drop(engine);
    assert!(containers::started_with(container).await.is_none());

    fs::create_dir_all(folder.join("contexts/meta/a")).unwrap();
    fs::write(folder.join("config.json"), r#"{"currentContext": "orbstack"}"#).unwrap();
    let context =
        r#"{"Name": "orbstack", "Endpoints": {"docker": {"Host": "unix:///somewhere/docker.sock"}}}"#;
    fs::write(folder.join("contexts/meta/a/meta.json"), context).unwrap();
    assert_eq!(containers::host_of_context(&folder).as_deref(), Some("unix:///somewhere/docker.sock"));
    fs::remove_dir_all(folder).unwrap();
}

/// Shows what runs here: `cargo test --lib what_runs_here -- --ignored --nocapture`
#[tokio::test]
#[ignore = "depends on this Mac"]
async fn what_runs_here() {
    let started = std::time::Instant::now();
    let containers = containers::list().await;
    let found = merge(containers, programs::listening());
    println!("{} ms", started.elapsed().as_millis());
    for found in found {
        println!("{:?} {} {} {}", found.project, found.name, found.product_label(), found.address());
    }
}
