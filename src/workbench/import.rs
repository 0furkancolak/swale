//! Connections of other database tools: names, hosts, users and databases. Passwords are never read. Their files
//! are opened only after the person chose to import, and nothing in them is changed.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context as _, Result, bail};
use serde_json::Value;

use crate::platform::settings_of_programs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    DBeaver,
    TablePlus,
    DataGrip,
    PgAdmin,
}

/// One connection as the other tool knows it. An empty text means that the tool did not say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub group: String,
    /// A scheme that Swale knows, such as `postgres`.
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub user: String,
    pub database: String,
}

impl Tool {
    /// shortcut: the files of TablePlus are read on a Mac only, upgrade when someone shows the ones of Windows and Linux.
    pub const ALL: &[Self] = if cfg!(not(target_os = "macos")) {
        &[Self::DBeaver, Self::DataGrip, Self::PgAdmin]
    } else {
        &[Self::DBeaver, Self::TablePlus, Self::DataGrip, Self::PgAdmin]
    };

    pub fn label(self) -> &'static str {
        match self {
            Self::DBeaver => "DBeaver",
            Self::TablePlus => "TablePlus",
            Self::DataGrip => "DataGrip",
            Self::PgAdmin => "pgAdmin",
        }
    }

    /// The files with its connections on this computer. Looks only whether they are there.
    pub fn files(self, home: &Path) -> Vec<PathBuf> {
        let settings = settings_of_programs(home);
        let candidates = match self {
            Self::DBeaver => {
                let data = if cfg!(windows) {
                    settings
                } else {
                    home.join(if cfg!(target_os = "macos") { "Library" } else { ".local/share" })
                };
                projects_in(&data.join("DBeaverData/workspace6"), |project| {
                    vec![project.join(".dbeaver/data-sources.json")]
                })
            }
            Self::TablePlus => ["com.tinyapp.TablePlus", "com.tinyapp.TablePlus-setapp"]
                .map(|app| settings.join(app).join("Data/Connections.plist"))
                .to_vec(),
            Self::DataGrip => projects_in(&settings.join("JetBrains"), |version| {
                projects_in(&version.join("projects"), |project| vec![project.join(".idea/dataSources.xml")])
            }),
            Self::PgAdmin if cfg!(windows) => vec![settings.join("pgAdmin/pgadmin4.db")],
            Self::PgAdmin => vec![home.join(".pgadmin/pgadmin4.db")],
        };
        candidates.into_iter().filter(|file| file.is_file()).collect()
    }

    /// What Swale has no driver for comes along with an empty scheme.
    pub fn read(self, file: &Path) -> Result<Vec<Found>> {
        Ok(match self {
            Self::DBeaver => read_dbeaver(&read_json(file)?),
            Self::TablePlus => read_tableplus(&json_of_plist(file)?),
            Self::DataGrip => read_datagrip(
                &read_text(file)?,
                &read_text(&file.with_extension("local.xml")).unwrap_or_default(),
            )?,
            Self::PgAdmin => read_pgadmin(&json_of_pgadmin(file)?),
        })
    }
}

fn projects_in(folder: &Path, files_of: impl Fn(&Path) -> Vec<PathBuf>) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else { return Vec::new() };
    let mut projects: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    projects.sort();
    projects.iter().flat_map(|project| files_of(project)).collect()
}

fn read_text(file: &Path) -> Result<String> {
    fs::read_to_string(file).with_context(|| said!("Could not read %{file}", file = file.display()))
}

fn read_json(file: &Path) -> Result<Value> {
    serde_json::from_str(&read_text(file)?)
        .with_context(|| said!("Could not understand %{file}", file = file.display()))
}

/// The scheme of Swale for the name another tool uses, or nothing when Swale has no driver for it.
fn scheme_of(name: &str) -> String {
    let name = name.to_lowercase();
    let known = [
        ("cockroach", "cockroachdb"),
        ("postgres", "postgres"),
        ("mariadb", "mariadb"),
        ("mysql", "mysql"),
        ("clickhouse", "clickhouse"),
        ("sqlite", "sqlite"),
        ("mongo", "mongodb"),
        ("redis", "redis"),
        ("sqlserver", "sqlserver"),
        ("sql server", "sqlserver"),
        ("mssql", "sqlserver"),
        ("microsoft", "sqlserver"),
    ];
    let scheme = known.iter().find(|(part, _)| name.contains(part)).map(|(_, scheme)| *scheme);
    scheme.unwrap_or_default().to_owned()
}

fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn port(value: &Value) -> Option<u16> {
    text(value).parse().ok().filter(|port| *port > 0)
}

// DBeaver

/// DBeaver keeps user names with the passwords in an encrypted file, which stays closed.
fn read_dbeaver(content: &Value) -> Vec<Found> {
    let connections = content["connections"].as_object().into_iter().flatten();
    let found = connections.map(|(_, connection)| {
        let settings = &connection["configuration"];
        let kind = format!("{} {}", text(&connection["provider"]), text(&connection["driver"]));
        let from_url = parse_jdbc(&text(&settings["url"])).unwrap_or_default();
        Found {
            name: text(&connection["name"]),
            group: text(&connection["folder"]),
            scheme: scheme_of(&kind),
            host: or(text(&settings["host"]), from_url.host),
            port: port(&settings["port"]).or(from_url.port),
            user: text(&settings["user"]),
            database: or(text(&settings["database"]), from_url.database),
        }
    });
    found.collect()
}

fn or(first: String, second: String) -> String {
    if first.is_empty() { second } else { first }
}

// TablePlus

/// macOS reads its own file format, in the binary form too.
fn json_of_plist(file: &Path) -> Result<Value> {
    json_from(Command::new("/usr/bin/plutil").args(["-convert", "json", "-o", "-", "--"]).arg(file))
}

fn read_tableplus(content: &Value) -> Vec<Found> {
    let connections = content.as_array().into_iter().flatten();
    let found = connections.map(|connection| {
        let scheme = scheme_of(&text(&connection["Driver"]));
        let path = text(&connection["DatabasePath"]);
        Found {
            name: text(&connection["ConnectionName"]),
            // Groups are in another file, by a number that says nothing to a person.
            group: String::new(),
            host: text(&connection["DatabaseHost"]),
            port: port(&connection["DatabasePort"]),
            user: text(&connection["DatabaseUser"]),
            database: if scheme == "sqlite" { path } else { text(&connection["DatabaseName"]) },
            scheme,
        }
    });
    found.collect()
}

// DataGrip

/// The user names are in a second file beside the first, `dataSources.local.xml`.
fn read_datagrip(content: &str, local_content: &str) -> Result<Vec<Found>> {
    let document =
        roxmltree::Document::parse(content).context(said!("The file of DataGrip could not be understood"))?;
    let local = roxmltree::Document::parse(local_content).ok();
    let sources = document.descendants().filter(|node| node.has_tag_name("data-source"));
    let found = sources.map(|source| {
        let child_text = |name: &str| {
            let child = source.children().find(|child| child.has_tag_name(name));
            child.and_then(|child| child.text()).unwrap_or_default().trim().to_owned()
        };
        let uuid = source.attribute("uuid");
        let local_source = local.as_ref().and_then(|local| {
            local
                .descendants()
                .find(|node| node.has_tag_name("data-source") && node.attribute("uuid") == uuid)
        });
        let user =
            local_source.and_then(|local| local.descendants().find(|node| node.has_tag_name("user-name")));
        let from_url = parse_jdbc(&child_text("jdbc-url")).unwrap_or_default();
        Found {
            name: source.attribute("name").unwrap_or_default().to_owned(),
            group: source.attribute("group-name").unwrap_or_default().to_owned(),
            user: user.and_then(|user| user.text()).unwrap_or_default().trim().to_owned(),
            ..from_url
        }
    });
    Ok(found.collect())
}

/// `jdbc:postgresql://host:5432/shop?user=x`. Nothing after the question mark is kept, because it can hold a
/// password.
fn parse_jdbc(url: &str) -> Option<Found> {
    let (kind, rest) = url.strip_prefix("jdbc:")?.split_once(':')?;
    let scheme = scheme_of(kind);
    if scheme == "sqlite" {
        return Some(Found { scheme, database: rest.split('?').next()?.to_owned(), ..Found::default() });
    }
    // Some drivers have a second name, as in `jdbc:mysql:aws://`.
    let rest = rest.split_once("//").map_or(rest, |(_, rest)| rest);
    let rest = rest.split(['?', ';']).next()?;
    let (server, database) = rest.split_once('/').unwrap_or((rest, ""));
    // Several servers for one connection: the first is where it starts. A name before @ is a login.
    let server = server.split(',').next()?.rsplit('@').next()?;
    let (host, port) = match server.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|character| character.is_ascii_digit()) => {
            (host, port.parse().ok())
        }
        _ => (server, None),
    };
    let database = or(database.to_owned(), jdbc_property(url, "databaseName"));
    Some(Found { scheme, host: host.to_owned(), port, database, ..Found::default() })
}

/// SQL Server writes `;databaseName=shop` where others have a path.
fn jdbc_property(url: &str, name: &str) -> String {
    let mut properties = url.split(';').skip(1).filter_map(|property| property.split_once('='));
    let property = properties.find(|(key, _)| key.eq_ignore_ascii_case(name));
    property.map(|(_, value)| value.to_owned()).unwrap_or_default()
}

// pgAdmin

/// Names every column it wants, so the saved password never leaves the file.
const PGADMIN_SERVERS: &str =
    "SELECT s.name, s.host, s.port, s.maintenance_db, s.username, g.name AS group_name
    FROM server s LEFT JOIN servergroup g ON g.id = s.servergroup_id ORDER BY g.name, s.name";

fn json_of_pgadmin(file: &Path) -> Result<Value> {
    let database = rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = database.prepare(PGADMIN_SERVERS)?;
    let servers = query.query_map([], |row| {
        let text = |column: &str| row.get::<_, Option<String>>(column);
        Ok(serde_json::json!({
            "name": text("name")?,
            "host": text("host")?,
            "port": row.get::<_, Option<i64>>("port")?,
            "maintenance_db": text("maintenance_db")?,
            "username": text("username")?,
            "group_name": text("group_name")?,
        }))
    })?;
    Ok(Value::Array(servers.collect::<Result<_, _>>().context(said!("The file could not be read"))?))
}

fn read_pgadmin(content: &Value) -> Vec<Found> {
    let servers = content.as_array().into_iter().flatten();
    let found = servers.map(|server| Found {
        name: text(&server["name"]),
        // Every server is in this one until the person makes another.
        group: Some(text(&server["group_name"])).filter(|group| group != "Servers").unwrap_or_default(),
        scheme: "postgres".into(),
        host: text(&server["host"]),
        port: port(&server["port"]),
        user: text(&server["username"]),
        database: text(&server["maintenance_db"]),
    });
    found.collect()
}

fn json_from(command: &mut Command) -> Result<Value> {
    let output = command.output().context(said!("A program of macOS that reads this file is missing"))?;
    if !output.status.success() {
        bail!(said!(
            "The file could not be read: %{stderr}",
            stderr = String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout).context(said!("The file could not be understood"))
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    fn found(name: &str, scheme: &str, host: &str, port: Option<u16>, user: &str, database: &str) -> Found {
        let [name, scheme, host, user, database] = [name, scheme, host, user, database].map(str::to_owned);
        Found { name, group: String::new(), scheme, host, port, user, database }
    }

    /// Where `Tool::files` looks for it on this system.
    fn place_of(tool: Tool) -> &'static str {
        match tool {
            Tool::DBeaver if cfg!(windows) => "AppData/Roaming/DBeaverData",
            Tool::DBeaver if cfg!(target_os = "macos") => "Library/DBeaverData",
            Tool::DBeaver => ".local/share/DBeaverData",
            Tool::DataGrip if cfg!(windows) => "AppData/Roaming/JetBrains",
            Tool::DataGrip if cfg!(target_os = "macos") => "Library/Application Support/JetBrains",
            Tool::DataGrip => ".config/JetBrains",
            Tool::PgAdmin if cfg!(windows) => "AppData/Roaming/pgAdmin",
            Tool::PgAdmin => ".pgadmin",
            Tool::TablePlus => "Library/Application Support/com.tinyapp.TablePlus",
        }
    }

    /// A home folder with one file in it.
    fn home_with(name: &str, file: &str, content: &str) -> PathBuf {
        let home = env::temp_dir().join(format!("swale-import-{name}-{}", std::process::id()));
        let file = home.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
        home
    }

    fn import(tool: Tool, home: &Path) -> Vec<Found> {
        let files = tool.files(home);
        assert_eq!(files.len(), 1);
        tool.read(&files[0]).unwrap()
    }

    #[test]
    fn reads_dbeaver_without_its_secrets() {
        let content = r#"{"folders": {"Work": {}}, "connections": {
            "postgres-jdbc-1": {"provider": "postgresql", "driver": "postgres-jdbc", "name": "Shop", "folder": "Work",
              "configuration": {"host": "db.example", "port": "5433", "database": "shop", "url": "jdbc:postgresql://db.example:5433/shop", "user": "ayse", "password": "secret"}},
            "generic": {"provider": "mysql", "driver": "mysql8", "name": "By URL",
              "configuration": {"url": "jdbc:mysql://my.example/crm?user=a&password=secret"}},
            "oracle": {"provider": "oracle", "driver": "oracle_thin", "name": "Old", "configuration": {"host": "x"}}}}"#;
        let home = home_with(
            "dbeaver",
            &format!("{}/workspace6/General/.dbeaver/data-sources.json", place_of(Tool::DBeaver)),
            content,
        );
        let imported = import(Tool::DBeaver, &home);
        let shop = found("Shop", "postgres", "db.example", Some(5433), "ayse", "shop");
        assert_eq!(imported[0], Found { group: "Work".into(), ..shop });
        assert_eq!(imported[1], found("By URL", "mysql", "my.example", None, "", "crm"));
        // There is no driver for it, so the person is told that it was left out.
        assert_eq!((imported[2].name.as_str(), imported[2].scheme.as_str()), ("Old", ""));
        assert_eq!(imported.len(), 3);
        assert!(!format!("{imported:?}").contains("secret"));
        fs::remove_dir_all(home).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_tableplus() {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><array>
            <dict><key>ConnectionName</key><string>Kasa</string><key>Driver</key><string>MariaDB</string>
              <key>DatabaseHost</key><string>10.0.0.5</string><key>DatabasePort</key><string>3307</string>
              <key>DatabaseUser</key><string>root</string><key>DatabaseName</key><string>kasa</string></dict>
            <dict><key>ConnectionName</key><string>File</string><key>Driver</key><string>SQLite</string>
              <key>DatabasePath</key><string>/tmp/a b.db</string></dict></array></plist>"#;
        let file = format!("{}/Data/Connections.plist", place_of(Tool::TablePlus));
        let home = home_with("tableplus", &file, content);
        assert_eq!(
            import(Tool::TablePlus, &home),
            [
                found("Kasa", "mariadb", "10.0.0.5", Some(3307), "root", "kasa"),
                found("File", "sqlite", "", None, "", "/tmp/a b.db"),
            ]
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reads_datagrip_with_the_names_from_its_second_file() {
        let content = r#"<project version="4"><component name="DataSourceManagerImpl">
            <data-source source="LOCAL" name="Ana" group-name="Prod" uuid="u1"><driver-ref>postgresql</driver-ref>
              <jdbc-url>jdbc:postgresql://a.example:6432,b.example/ana?password=secret</jdbc-url></data-source>
            <data-source source="LOCAL" name="Rapor" uuid="u2">
              <jdbc-url>jdbc:sqlserver://r.example:1433;databaseName=rapor;password=secret</jdbc-url></data-source>
            </component></project>"#;
        let local = r#"<project version="4"><component><data-source name="Ana" uuid="u1"><user-name>mehmet</user-name></data-source></component></project>"#;
        let folder = format!("{}/DataGrip2026.2/projects/default/.idea", place_of(Tool::DataGrip));
        let home = home_with("datagrip", &format!("{folder}/dataSources.xml"), content);
        fs::write(home.join(&folder).join("dataSources.local.xml"), local).unwrap();
        let imported = import(Tool::DataGrip, &home);
        let ana = found("Ana", "postgres", "a.example", Some(6432), "mehmet", "ana");
        assert_eq!(imported[0], Found { group: "Prod".into(), ..ana });
        assert_eq!(imported[1], found("Rapor", "sqlserver", "r.example", Some(1433), "", "rapor"));
        assert!(!format!("{imported:?}").contains("secret"));
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reads_pgadmin_and_leaves_the_password_column_alone() {
        let home = home_with("pgadmin", &format!("{}/note", place_of(Tool::PgAdmin)), "");
        let file = home.join(place_of(Tool::PgAdmin)).join("pgadmin4.db");
        let database = rusqlite::Connection::open(file).unwrap();
        let made = database.execute_batch(
            "create table servergroup (id integer, name text);
             create table server (servergroup_id integer, name text, host text, port integer, maintenance_db text, username text, password text);
             insert into servergroup values (1, 'Servers'), (2, 'Test');
             insert into server values (1, 'Yerel', 'localhost', 5432, 'postgres', 'ben', 'secret'), (2, 'Uzak', 'u.example', 5433, 'x', 'o', 'secret');",
        );
        made.unwrap();
        drop(database);
        let imported = import(Tool::PgAdmin, &home);
        assert_eq!(imported[0], found("Yerel", "postgres", "localhost", Some(5432), "ben", "postgres"));
        assert_eq!((imported[1].group.as_str(), imported.len()), ("Test", 2));
        fs::remove_dir_all(home).unwrap();
    }
}
