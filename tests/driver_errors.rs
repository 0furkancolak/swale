//! No driver may repeat a password when it cannot connect. Nothing listens on port 1.

use swale::db::Server;

const PASSWORD: &str = "hunter2-geheim";

async fn error_of(url: &str, password: Option<&str>) -> String {
    match Server::connect(url, password).await {
        Ok(_) => panic!("{url} connected"),
        Err(error) => format!("{error} {error:#} {error:?}"),
    }
}

#[tokio::test]
async fn no_error_repeats_a_password() {
    for scheme in ["postgres", "mysql", "clickhouse", "redis", "qdrant", "sqlserver", "nonsense"] {
        let urls = [
            format!("{scheme}://ayse@127.0.0.1:1/0"),
            format!("{scheme}://ayse:{PASSWORD}@127.0.0.1:1/0"),
            format!("{scheme}://ayse@127.0.0.1:1/0?passwrod={PASSWORD}"),
            format!("{scheme}://ayse@127.0.0.1:1/0?sslmode={PASSWORD}&ssl-mode={PASSWORD}"),
            format!("{scheme}://ayse@127.0.0.1:1/0?connect_timeout={PASSWORD}"),
            format!("{scheme}://ayse:{PASSWORD}@"),
            format!("{scheme}://ayse:{PASSWORD}@ho st/0"),
            format!("{scheme}:{PASSWORD}"),
        ];
        for url in urls {
            let error = error_of(&url, Some(PASSWORD)).await;
            assert!(!error.contains(PASSWORD), "{url}: {error}");
        }
    }
    // MongoDB waits 30 seconds for a server, so only texts that it refuses at once.
    for options in
        [format!("passwrod={PASSWORD}"), format!("tls={PASSWORD}"), format!("authMechanism={PASSWORD}")]
    {
        let url = format!("mongodb://ayse@127.0.0.1:1/0?serverSelectionTimeoutMS=200&{options}");
        let error = error_of(&url, Some(PASSWORD)).await;
        assert!(!error.contains(PASSWORD), "{url}: {error}");
    }
}
