//! Logs in to a database that runs here, after the person clicked it. docs/DISCOVERY.md has the rules: only logins
//! that belong to this server or to this person, each once, and never a guessed password.

use std::{fmt, time::Duration};

use anyhow::Result;
use tokio::{net::TcpStream, time::timeout};

use super::{ANSWER_TIMEOUT, Found, HOST, client_files::ClientFiles, containers, started_with::StartedWith};
use crate::{
    connection_url::ConnectionUrl,
    connections::Connection,
    db::Engine,
    secrets::{self, Credentials, Secret},
};

/// A server that accepts the connection and then says nothing ends the attempt. Shorter than what the drivers wait.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(8);

/// How the servers and drivers say that this login is not the right one, in lowercase.
/// shortcut: a server that speaks another language is not understood and its own words are shown, add them when
/// someone runs one.
const REFUSALS: [&str; 18] = [
    "authentication failed",
    "authentication required",
    "requires authentication",
    "password missing",
    "no pg_hba.conf entry",
    "role \"",
    "access denied",
    "login failed",
    "noauth",
    "wrongpass",
    "invalid password",
    "without any password configured",
    "asks for a user name and a password",
    "password are incorrect",
    "missing authentication credentials",
    "unable to authenticate",
    "unauthorized",
    "api key",
];

/// One login to try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Way {
    pub user: String,
    pub password: Option<Secret>,
    /// Empty for the usual one.
    pub database: String,
}

/// Why nothing was opened, as a sentence for the person.
#[derive(Debug, PartialEq, Eq)]
pub enum NotLoggedIn {
    NoAnswer {
        address: String,
    },
    NeedsPassword {
        name: String,
    },
    /// It answered, and what it said is not about the login.
    Failed {
        reason: String,
    },
}

impl fmt::Display for NotLoggedIn {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        let text = match self {
            Self::NoAnswer { address } => {
                tr!("Nothing answers at %{address}. The database may still be starting.", address)
            }
            Self::NeedsPassword { name } => tr!("%{name} needs a password.", name),
            Self::Failed { reason } => tr!("Logging in did not work: %{reason}", reason),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for NotLoggedIn {}

/// Logs in, and puts the password that worked into the keychain. The connection is not in the list yet. Must run
/// inside a tokio runtime.
pub async fn log_in(found: Found) -> Result<Connection> {
    let (connection, credentials) = find_way(&found).await?;
    let saved_for = connection.clone();
    // The keychain may ask the person first, so this can take a while.
    tokio::task::spawn_blocking(move || secrets::save(&saved_for, &credentials)).await??;
    Ok(connection)
}

async fn find_way(found: &Found) -> Result<(Connection, Credentials)> {
    let no_answer = || NotLoggedIn::NoAnswer { address: found.address() };
    // Before anything secret is read.
    let reached = timeout(ANSWER_TIMEOUT, TcpStream::connect((HOST, found.port))).await;
    drop(reached.map_err(|_| no_answer())?.map_err(|_| no_answer())?);

    let started_with = match &found.container {
        Some(container) => containers::started_with(container).await,
        None => None,
    };
    let client_files = tokio::task::spawn_blocking(ClientFiles::read).await?;
    let mut was_refused = false;
    let mut last_failure = None;
    for way in ways(found, started_with.as_ref(), &client_files) {
        let url = ConnectionUrl { user: way.user, database: way.database, ..found.url() };
        let connection = Connection::new(found.name.clone(), url.to_url()?);
        let credentials = Credentials { password: way.password, options: Vec::new() };
        let opened = timeout(LOGIN_TIMEOUT, connection.open_with("", &credentials)).await;
        match opened.map_err(|_| no_answer())? {
            Ok(_) => return Ok((connection, credentials)),
            Err(error) => {
                let reason = secrets::hide_in(&format!("{error:#}"), &credentials);
                if is_refusal(&reason) { was_refused = true } else { last_failure = Some(reason) }
            }
        }
    }
    Err(match last_failure {
        Some(reason) if !was_refused => NotLoggedIn::Failed { reason },
        _ => NotLoggedIn::NeedsPassword { name: found.name.clone() },
    }
    .into())
}

/// Every login in the order to try them: what the container was started with, what this person gave to other
/// clients, and the usual user without a password.
fn ways(found: &Found, started_with: Option<&StartedWith>, client_files: &ClientFiles) -> Vec<Way> {
    let mut ways = started_with.map(|started| started.ways(found.product)).unwrap_or_default();
    // A password of the person goes to no program that only its port speaks for.
    if !found.is_guess {
        ways.extend(client_files.way(found.product, found.port));
    }
    let without_password =
        |user: &str| Way { user: user.to_owned(), password: None, database: String::new() };
    // SQL Server has no login without a password, and may lock an account that is tried.
    if found.product.engine() != Engine::SqlServer {
        ways.push(without_password(found.product.usual_user()));
    }
    // An installation on this computer names the first user after the person. A container knows no such name.
    if found.product.engine() == Engine::Postgres && found.container.is_none() {
        ways.extend(client_files.login_name.as_deref().map(without_password));
    }
    let mut once: Vec<Way> = Vec::new();
    for way in ways {
        if !once.iter().any(|tried| tried.user == way.user && tried.password == way.password) {
            once.push(way);
        }
    }
    once
}

fn is_refusal(reason: &str) -> bool {
    let reason = reason.to_lowercase();
    REFUSALS.iter().any(|refusal| reason.contains(refusal))
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
    };

    use super::*;
    use crate::{discovery::ContainerAddress, products::Product};

    fn found(engine: Engine, port: u16) -> Found {
        Found {
            name: "shop".to_owned(),
            product: Product::of_engine(engine),
            is_guess: false,
            version: None,
            port,
            project: None,
            is_tunnel: false,
            container: None,
        }
    }

    fn in_container(engine: Engine) -> Found {
        let container = ContainerAddress { socket: "/nowhere".into(), id: "0a1b".to_owned() };
        Found { container: Some(container), ..found(engine, 5432) }
    }

    fn started_with(variables: &str) -> StartedWith {
        StartedWith::read(format!(r#"{{"Config": {{"Env": [{variables}]}}}}"#).as_bytes()).unwrap()
    }

    fn client_files() -> ClientFiles {
        ClientFiles {
            pgpass: Some(Secret::new("localhost:*:*:mine:from-file".to_owned())),
            login_name: Some("ayse".to_owned()),
            ..ClientFiles::default()
        }
    }

    /// The user and the password of each, in order.
    fn tried(ways: &[Way]) -> Vec<(&str, &str)> {
        ways.iter()
            .map(|way| (way.user.as_str(), way.password.as_ref().map(Secret::expose).unwrap_or_default()))
            .collect()
    }

    #[test]
    fn the_container_comes_first_then_the_files_of_the_person_then_no_password() {
        let started = started_with(r#""POSTGRES_USER=shop", "POSTGRES_PASSWORD=pw""#);
        let in_order = ways(&in_container(Engine::Postgres), Some(&started), &client_files());
        assert_eq!(tried(&in_order), [("shop", "pw"), ("mine", "from-file"), ("postgres", "")]);

        let program = ways(&found(Engine::Postgres, 5432), None, &client_files());
        assert_eq!(tried(&program), [("mine", "from-file"), ("postgres", ""), ("ayse", "")]);
    }

    #[test]
    fn each_login_is_tried_once_and_few_of_them() {
        // Without a password it is the same login as the last one.
        let started = started_with(r#""POSTGRES_USER=postgres", "POSTGRES_HOST_AUTH_METHOD=trust""#);
        let nothing = ClientFiles::default();
        assert_eq!(
            tried(&ways(&in_container(Engine::Postgres), Some(&started), &nothing)),
            [("postgres", "")]
        );
        let named_postgres =
            ClientFiles { login_name: Some("postgres".to_owned()), ..ClientFiles::default() };
        assert_eq!(tried(&ways(&found(Engine::Postgres, 5432), None, &named_postgres)), [("postgres", "")]);

        assert!(ways(&found(Engine::SqlServer, 1433), None, &client_files()).is_empty());
        assert_eq!(tried(&ways(&found(Engine::Redis, 6379), None, &client_files())), [("", "")]);
    }

    #[test]
    fn a_program_known_by_its_port_gets_no_password_of_the_person() {
        let guess = Found { is_guess: true, ..found(Engine::Postgres, 5432) };
        assert_eq!(tried(&ways(&guess, None, &client_files())), [("postgres", ""), ("ayse", "")]);
    }

    #[test]
    fn a_refused_login_is_told_from_other_errors() {
        for refusal in [
            "password authentication failed for user \"shop\"",
            "invalid configuration: password missing",
            "role \"ayse\" does not exist",
            "Access denied for user 'root'@'172.17.0.1' (using password: NO)",
            "NOAUTH Authentication required.",
            "Command listDatabases requires authentication",
            "Login failed for user 'sa'.",
            "Must provide an API key or an Authorization bearer token",
        ] {
            assert!(is_refusal(refusal), "{refusal}");
        }
        for other in ["connection closed", "database \"orders\" does not exist", "Too many connections"] {
            assert!(!is_refusal(other), "{other}");
        }
    }

    #[tokio::test]
    async fn a_silent_port_is_told_from_a_missing_password() {
        let error = log_in(found(Engine::Postgres, 1)).await.unwrap_err();
        let expected = NotLoggedIn::NoAnswer { address: "localhost:1".to_owned() };
        assert_eq!(error.downcast_ref(), Some(&expected));
    }

    /// The server refuses every command like a Redis that wants a password, and counts who asks.
    #[tokio::test]
    async fn a_refused_login_asks_for_the_password_after_one_try() {
        let listener = TcpListener::bind((HOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, mut logins) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let sender = sender.clone();
                tokio::spawn(async move {
                    let mut request = [0; 1024];
                    let mut has_asked = false;
                    while let Ok(length @ 1..) = client.read(&mut request).await {
                        if !has_asked {
                            has_asked = true;
                            sender.send(()).unwrap();
                        }
                        // Every command begins with a star.
                        let commands = request[..length].iter().filter(|byte| **byte == b'*').count();
                        let refusal = "-NOAUTH Authentication required.\r\n".repeat(commands);
                        if client.write_all(refusal.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        let error = log_in(found(Engine::Redis, port)).await.unwrap_err();
        assert_eq!(error.to_string(), "shop needs a password.");
        assert!(logins.try_recv().is_ok() && logins.try_recv().is_err(), "it was not tried exactly once");
    }
}
