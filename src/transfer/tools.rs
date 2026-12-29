//! The tools of the engines for backups: which one fits a server, and how it logs in.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail, ensure};
use mysql_async::Opts;
use tokio_postgres::config::{Config, Host, SslMode};

use crate::db::{Engine, Server};

/// The password cannot be typed for a tool there, and has no other safe way to it.
pub const NOT_ON_WINDOWS: &str = phrase!("Swale cannot run the backup tools of an engine on Windows yet");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    BackUp,
    Restore,
}

/// A tool that is installed and fits the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    pub path: PathBuf,
    pub version: u32,
}

/// Everything about the connection except the password.
#[derive(Clone, Debug)]
pub struct Login {
    engine: Engine,
    is_mariadb: bool,
    host: String,
    port: u16,
    user: String,
    pub database: String,
    tls: Tls,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tls {
    Off,
    Preferred,
    Verified,
}

impl Login {
    pub async fn of(server: &Server) -> Result<(Self, Option<String>)> {
        ensure!(cfg!(unix), said!(NOT_ON_WINDOWS));
        let database = server.current_database().await?;
        ensure!(!database.is_empty(), said!("Open one database first"));
        let (_, is_mariadb) = version(server).await?;
        match server {
            Server::Postgres(postgres) => of_postgres(postgres.config(), database),
            Server::MySql(mysql) => Ok(of_mysql(mysql.options(), database, is_mariadb)),
            other => bail!(said!("Swale has no backup for %{engine} yet", engine = other.engine().label())),
        }
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn on_database(&self, database: &str) -> Self {
        Self { database: database.to_owned(), ..self.clone() }
    }

    pub fn is_mariadb(&self) -> bool {
        self.is_mariadb
    }

    pub fn postgres_arguments(&self) -> Vec<String> {
        let tls = match self.tls {
            Tls::Off => "sslmode=disable",
            Tls::Preferred => "sslmode=prefer",
            // Checks the certificate against the ones the system trusts, as Swale does.
            Tls::Verified => "sslmode=verify-full sslrootcert=system",
        };
        let name = connection_value(&self.database);
        vec![
            format!("--host={}", self.host),
            format!("--port={}", self.port),
            format!("--username={}", self.user),
            format!("--dbname=dbname={name} {tls}"),
        ]
    }

    pub fn mysql_arguments(&self) -> Vec<String> {
        let mut arguments = vec![
            // First, or it is ignored. Files of the person could change what a backup holds.
            "--no-defaults".to_owned(),
            format!("--host={}", self.host),
            format!("--port={}", self.port),
            "--protocol=TCP".into(),
            format!("--user={}", self.user),
        ];
        arguments.extend(match (self.is_mariadb, self.tls) {
            (false, Tls::Off) => vec!["--ssl-mode=DISABLED".to_owned()],
            (false, Tls::Preferred) => vec!["--ssl-mode=PREFERRED".into()],
            (false, Tls::Verified) => vec!["--ssl-mode=VERIFY_IDENTITY".into()],
            (true, Tls::Off) => vec!["--skip-ssl".into()],
            (true, Tls::Preferred) => vec!["--ssl".into(), "--skip-ssl-verify-server-cert".into()],
            (true, Tls::Verified) => vec!["--ssl".into(), "--ssl-verify-server-cert".into()],
        });
        arguments
    }
}

fn of_postgres(config: &Config, database: String) -> Result<(Login, Option<String>)> {
    let host = match config.get_hosts().first() {
        Some(Host::Tcp(host)) => host.clone(),
        #[cfg(unix)]
        Some(Host::Unix(folder)) => folder.display().to_string(),
        None => bail!(said!("The connection has no host")),
    };
    let tls = match config.get_ssl_mode() {
        SslMode::Disable => Tls::Off,
        SslMode::Prefer => Tls::Preferred,
        _ => Tls::Verified,
    };
    let login = Login {
        engine: Engine::Postgres,
        is_mariadb: false,
        host,
        port: config.get_ports().first().copied().unwrap_or(5432),
        user: config.get_user().unwrap_or_default().to_owned(),
        database,
        tls,
    };
    let password = config.get_password().map(|bytes| String::from_utf8(bytes.to_vec()));
    Ok((login, password.transpose().context(said!("The password is not UTF-8"))?))
}

fn of_mysql(options: &Opts, database: String, is_mariadb: bool) -> (Login, Option<String>) {
    let tls = match options.ssl_opts() {
        None => Tls::Off,
        Some(ssl) if ssl.accept_invalid_certs() => Tls::Preferred,
        Some(_) => Tls::Verified,
    };
    let login = Login {
        engine: Engine::MySql,
        is_mariadb,
        host: options.ip_or_hostname().to_owned(),
        port: options.tcp_port(),
        user: options.user().unwrap_or_default().to_owned(),
        database,
        tls,
    };
    (login, options.pass().map(str::to_owned))
}

/// Quoted for a libpq connection string.
fn connection_value(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Finds a tool that knows this server, or says plainly what is missing. Blocks.
pub fn find_tool(login: &Login, server_version: u32, task: Task) -> Result<Tool> {
    let names: &[&str] = match (login.engine, login.is_mariadb, task) {
        (Engine::Postgres, _, Task::BackUp) => &["pg_dump"],
        (Engine::Postgres, _, Task::Restore) => &["pg_restore"],
        (_, true, Task::BackUp) => &["mariadb-dump"],
        (_, true, Task::Restore) => &["mariadb"],
        (_, false, Task::BackUp) => &["mysqldump"],
        (_, false, Task::Restore) => &["mysql"],
    };
    find_tool_in(&program_folders(), login, server_version, names)
}

fn find_tool_in(folders: &[PathBuf], login: &Login, server_version: u32, names: &[&str]) -> Result<Tool> {
    let product = if login.is_mariadb { "MariaDB" } else { login.engine.label() };
    let mut newest: Option<Tool> = None;
    for path in folders.iter().flat_map(|folder| names.iter().map(move |name| folder.join(name))) {
        let Some(version) = tool_version(&path) else { continue };
        if newest.as_ref().is_none_or(|known| version > known.version) {
            newest = Some(Tool { path, version });
        }
    }
    let name = names[0];
    match newest {
        Some(tool) if tool.version >= server_version => Ok(tool),
        Some(tool) => bail!(said!(
            "The server runs %{product} %{server_version}, and the installed %{name} is version %{version}. Install the \
             %{product} %{server_version} tools to continue.",
            product,
            server_version,
            name,
            version = tool.version
        )),
        None => bail!(said!(
            "%{name} is not installed. Install the %{product} %{server_version} tools to continue.",
            name,
            product,
            server_version
        )),
    }
}

/// An app started from the Finder has a short PATH, so the usual places are looked at too.
fn program_folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> =
        env::var_os("PATH").map(|path| env::split_paths(&path).collect()).unwrap_or_default();
    folders.extend(["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"].map(PathBuf::from));
    let with_versions = [
        "/opt/homebrew/opt",
        "/usr/local/opt",
        "/Applications/Postgres.app/Contents/Versions",
        "/Library/PostgreSQL",
        "/usr/local",
    ];
    for parent in with_versions {
        let Ok(entries) = fs::read_dir(parent) else { continue };
        folders.extend(entries.flatten().map(|entry| entry.path().join("bin")));
    }
    folders
}

/// The major version from `pg_dump (PostgreSQL) 17.2`, `mysqldump  Ver 9.7.1 for macos` or
/// `mariadb-dump from 11.8.2-MariaDB`. None when there is no such program.
fn tool_version(path: &Path) -> Option<u32> {
    if !path.is_file() {
        return None;
    }
    let output = Command::new(path).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    // An old mysqldump says `Ver 10.13 Distrib 5.7.44`, and only the second number is the server's.
    let text = text.split_once("Distrib ").map_or(text.as_str(), |(_, rest)| rest);
    let word = text.split_whitespace().find(|word| word.starts_with(|first: char| first.is_ascii_digit()))?;
    word.split(|character: char| !character.is_ascii_digit()).next()?.parse().ok()
}

/// The major version, such as 17 or 8, and whether it is MariaDB.
pub async fn version(server: &Server) -> Result<(u32, bool)> {
    let query = match server.engine() {
        Engine::Postgres => "SHOW server_version",
        _ => "SELECT VERSION()",
    };
    let result = server.run(query, 1).await?;
    let text = result.rows.into_iter().next().and_then(|row| row.into_iter().next()).flatten();
    let text = text.unwrap_or_default();
    let major = text.split(|character: char| !character.is_ascii_digit()).next().unwrap_or_default();
    Ok((major.parse().unwrap_or(0), text.contains("MariaDB")))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn login(engine: Engine) -> Login {
        Login {
            engine,
            is_mariadb: false,
            host: "db".into(),
            port: 1,
            user: "me".into(),
            database: "it's".into(),
            tls: Tls::Verified,
        }
    }

    #[test]
    fn an_old_or_missing_tool_is_named_plainly() {
        let folder = env::temp_dir().join(format!("swale-tools-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let find = |version| {
            find_tool_in(std::slice::from_ref(&folder), &login(Engine::Postgres), version, &["pg_dump"])
        };
        assert!(
            find(17)
                .unwrap_err()
                .to_string()
                .starts_with("pg_dump is not installed. Install the PostgreSQL 17")
        );
        let tool = folder.join("pg_dump");
        fs::write(&tool, "#!/bin/sh\necho 'pg_dump (PostgreSQL) 16.4 (Homebrew)'\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(find(17).unwrap_err().to_string().contains("version 16"));
        assert_eq!(find(16).unwrap(), Tool { path: tool, version: 16 });
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_strange_database_name_stays_one_value() {
        let arguments = login(Engine::Postgres).postgres_arguments();
        assert_eq!(arguments[3], r"--dbname=dbname='it\'s' sslmode=verify-full sslrootcert=system");
    }
}
