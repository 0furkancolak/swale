//! Saved connections: a JSON file that only this user can read, without passwords. `secrets` has those.

use std::{
    env, fs,
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    connection_url,
    db::{Opening, Server},
    discovery, platform, practice,
    secrets::{self, Credentials, IsTunnelled, Secret},
    session_settings::{self, Setting},
    tunnel,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Environment {
    Production,
    Staging,
    Development,
}

impl Environment {
    pub const ALL: [Self; 3] = [Self::Production, Self::Staging, Self::Development];

    /// In English, as the log and the clients get it. The window translates it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Production => phrase!("Production"),
            Self::Staging => phrase!("Staging"),
            Self::Development => phrase!("Development"),
        }
    }

    /// What the name and host say. None when the person has to say it, because a server on another computer is
    /// never taken for a harmless one.
    pub fn suggest(name: &str, url: &str) -> Option<Self> {
        const PRODUCTION_WORDS: [&str; 7] =
            ["prod", "production", "prd", "live", "canli", "canlı", "primary"];
        let parsed = connection_url::parse(url).map(|pasted| pasted.url);
        let host = parsed.as_ref().map(|url| url.host.as_str()).unwrap_or_default();
        let database = parsed.as_ref().map(|url| url.database.as_str()).unwrap_or_default();
        let text = format!("{name} {host} {database}").to_lowercase();
        let mut words = text.split(|character: char| !character.is_alphanumeric());
        // "prod1" and "production2" too, but not "products".
        let looks_like_production = words.any(|word| {
            PRODUCTION_WORDS.contains(&word.trim_end_matches(|digit: char| digit.is_ascii_digit()))
        });
        if looks_like_production {
            Some(Self::Production)
        } else if connection_url::parse(url).is_some() && is_on_this_computer(url) {
            Some(Self::Development)
        } else {
            None
        }
    }
}

/// Whether the server is on this computer, so nothing travels over a network. A tunnel that someone opened by hand
/// also looks like this.
pub fn is_on_this_computer(url: &str) -> bool {
    let Some(pasted) = connection_url::parse(url) else { return false };
    let host = pasted.url.host.trim_matches(['[', ']']).to_lowercase();
    let is_loopback = host.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback());
    pasted.url.product.engine().is_file() || host == "localhost" || is_loopback
}

/// What MCP clients on this computer may see of a connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientAccess {
    #[default]
    Nothing,
    /// Names, types, keys and relations, and proposals that wait for the person.
    Structure,
    /// Also rows, a few at a time.
    Rows,
}

/// To tell connections apart at a glance. The environment has its own mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionColor {
    Blue,
    Yellow,
    Orange,
    Pink,
    Purple,
}

impl ConnectionColor {
    pub const ALL: [Self; 5] = [Self::Blue, Self::Yellow, Self::Orange, Self::Pink, Self::Purple];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    /// Names the password in the keychain, so it never changes.
    pub id: String,
    pub name: String,
    /// Never contains a password.
    pub url: String,
    /// What one would type after `ssh` to get near the server, whose address in the URL counts from there. Empty
    /// for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_server: String,
    /// SET statements for every session. Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_settings: String,
    /// Empty for none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_favourite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<ConnectionColor>,
    /// The person switched on a copy in iCloud Keychain. It has to follow every change of the details.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_in_icloud: bool,
    /// None until the person says it. Counts as production until then.
    #[serde(default)]
    pub environment: Option<Environment>,
    /// The person agreed to send the password without encryption to this server.
    #[serde(default)]
    pub allows_plain_password: bool,
    #[serde(default)]
    pub client_access: ClientAccess,
}

impl Connection {
    pub fn new(name: String, url: String) -> Self {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let environment = Environment::suggest(&name, &url);
        Self {
            id: format!("{:x}", since_epoch.as_nanos()),
            name,
            url,
            ssh_server: String::new(),
            session_settings: String::new(),
            group: String::new(),
            is_favourite: false,
            color: None,
            is_in_icloud: false,
            environment,
            allows_plain_password: false,
            client_access: ClientAccess::Nothing,
        }
    }

    /// Reaches the server through another one. An address such as localhost is not this computer then.
    pub fn through(self, ssh_server: String) -> Self {
        if ssh_server.is_empty() {
            return self;
        }
        let connection = Self { ssh_server, ..self };
        Self { environment: connection.suggested_environment(), ..connection }
    }

    fn suggested_environment(&self) -> Option<Environment> {
        if self.ssh_server.is_empty() {
            Environment::suggest(&self.name, &self.url)
        } else {
            discovery::environment_behind_tunnel(&self.name, &self.url)
        }
    }

    /// The port on this computer that this goes to. A tunnel that someone opened by hand may listen there. None for a
    /// file, and when Swale opens the tunnel itself.
    pub fn port_on_this_computer(&self) -> Option<u16> {
        let url = connection_url::parse(&self.url)?.url;
        let is_here = self.ssh_server.is_empty() && is_on_this_computer(&self.url);
        let port = url.port.unwrap_or(url.product.default_port());
        (is_here && !url.product.engine().is_file()).then_some(port)
    }

    /// The same saved connection with new details. What was allowed for the old server is not allowed for another.
    pub fn with_details(&self, name: String, url: String, ssh_server: String) -> Self {
        let is_same_server = server_of(&self.url) == server_of(&url) && self.ssh_server == ssh_server;
        if is_same_server {
            return Self { name, url, ..self.clone() };
        }
        Self {
            id: self.id.clone(),
            group: self.group.clone(),
            is_favourite: self.is_favourite,
            color: self.color,
            is_in_icloud: self.is_in_icloud,
            ..Self::new(name, url).through(ssh_server)
        }
    }

    /// Connects with the saved password, which only leaves the keychain for this. Must run inside a tokio runtime.
    pub async fn open(&self, database: &str) -> Result<Arc<Server>> {
        let saved_for = self.clone();
        // The keychain may ask the person first, so this can take a while.
        let credentials = tokio::task::spawn_blocking(move || secrets::load(&saved_for)).await??;
        self.open_with(database, &credentials).await
    }

    /// Every connection of Swale is made here. The form uses it while the details are not saved yet.
    pub async fn open_with(&self, database: &str, credentials: &Credentials) -> Result<Arc<Server>> {
        let url = self.url_of_database(database)?;
        if !self.ssh_server.is_empty() {
            secrets::check_encryption(self, credentials, IsTunnelled::Yes)?;
            return tunnel::connect(self, &url, credentials).await;
        }
        secrets::check_encryption(self, credentials, IsTunnelled::No)?;
        let url = secrets::url_for_driver(&url, credentials)?;
        let settings = self.parse_session_settings()?;
        let opening = Opening {
            password: credentials.password.as_ref().map(Secret::expose),
            is_tunnelled: IsTunnelled::No,
            settings: &settings,
        };
        Ok(Arc::new(Server::connect_with(url.expose(), &opening).await?))
    }

    pub fn parse_session_settings(&self) -> Result<Vec<Setting>> {
        if self.session_settings.trim().is_empty() {
            return Ok(Vec::new());
        }
        let parsed = connection_url::parse(&self.url).context(said!("This is not a valid connection URL"))?;
        session_settings::parse(parsed.url.product.engine(), &self.session_settings)
    }

    /// The URL of another database on the same server. Empty is the usual one.
    pub fn url_of_database(&self, database: &str) -> Result<String> {
        if database.is_empty() {
            return Ok(self.url.clone());
        }
        let mut url =
            connection_url::parse(&self.url).context(said!("This is not a valid connection URL"))?.url;
        // There the name is a path, and would open any file of this computer.
        ensure!(!url.product.engine().is_file(), said!("A file has no other databases"));
        url.database = database.to_owned();
        url.to_url()
    }

    /// Whether AI needs an answer of the person for each reading of rows, and the name of the connection for a change. A connection that nobody
    /// marked yet counts as production.
    pub fn is_protected(&self) -> bool {
        !matches!(self.environment, Some(Environment::Staging | Environment::Development))
    }

    /// Such as "Production", or "Not marked". In English, like `Environment::label`.
    pub fn environment_label(&self) -> &'static str {
        if practice::path_of(&self.url).is_some() {
            return phrase!("Practice");
        }
        self.environment.map_or(phrase!("Not marked"), Environment::label)
    }
}

fn server_of(url: &str) -> Option<(String, Option<u16>, bool)> {
    let url = connection_url::parse(url)?.url;
    Some((url.host.to_lowercase(), url.port, url.requires_tls))
}

pub struct ConnectionStore {
    file: PathBuf,
}

impl ConnectionStore {
    pub fn open_default() -> Result<Self> {
        Ok(Self::in_folder(data_folder()?))
    }

    pub fn in_folder(folder: PathBuf) -> Self {
        Self { file: folder.join("connections.json") }
    }

    /// Other files about the connections are kept beside theirs.
    pub fn folder(&self) -> PathBuf {
        self.file.parent().unwrap_or(Path::new("")).to_owned()
    }

    pub fn load(&self) -> Result<Vec<Connection>> {
        let content = match fs::read(&self.file) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            content => {
                content.with_context(|| said!("Could not read %{file}", file = self.file.display()))?
            }
        };
        // Files of older versions were readable by everyone on this computer.
        restrict_to_this_user(&self.file)?;
        let could_not_understand = || said!("Could not understand %{file}", file = self.file.display());
        let mut connections: Vec<Connection> =
            serde_json::from_slice(&content).with_context(could_not_understand)?;
        let fields: Vec<serde_json::Value> =
            serde_json::from_slice(&content).with_context(could_not_understand)?;
        for (connection, fields) in connections.iter_mut().zip(fields) {
            // Older versions did not write it. A null was left on purpose, such as for a tunnel.
            if fields.get("environment").is_none() {
                connection.environment = connection.suggested_environment();
            }
        }
        Ok(connections)
    }

    /// Refuses a URL with a password in it, whoever put it there.
    pub fn save(&self, connections: &[Connection]) -> Result<()> {
        if let Some(leaking) = connections.iter().find(|connection| secrets::is_in_url(&connection.url)) {
            bail!(said!(
                "%{leaking} was not saved, because its URL contains a password",
                leaking = leaking.name
            ));
        }
        write_private_file(&self.file, &serde_json::to_vec_pretty(connections)?)
    }
}

/// Writes a new file and then swaps it in, so a crash halfway keeps the old one. Only this user can read it.
pub fn write_private_file(file: &Path, content: &[u8]) -> Result<()> {
    let could_not_save = || said!("Could not save %{file}", file = file.display());
    if let Some(folder) = file.parent() {
        make_private_folder(folder)?;
    }
    let mut new_file = file.as_os_str().to_owned();
    new_file.push(format!(".{}.new", std::process::id()));
    let new_file = PathBuf::from(new_file);
    // Whatever is there is left over from a crash, or somebody's link to another place.
    if let Err(error) = fs::remove_file(&new_file)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(error).with_context(could_not_save);
    }
    let mut opened =
        platform::private_file().write(true).create_new(true).open(&new_file).with_context(could_not_save)?;
    opened.write_all(content).and_then(|()| opened.sync_all()).with_context(could_not_save)?;
    fs::rename(&new_file, file).with_context(could_not_save)
}

pub fn make_private_folder(folder: &Path) -> Result<()> {
    platform::make_private_folder(folder)
        .with_context(|| said!("Could not make %{folder}", folder = folder.display()))
}

fn restrict_to_this_user(file: &Path) -> Result<()> {
    platform::restrict_to_this_user(file)
        .with_context(|| said!("Could not protect %{file}", file = file.display()))?;
    if let Some(folder) = file.parent() {
        make_private_folder(folder)?;
    }
    Ok(())
}

/// `SWALE_DATA_DIR` replaces the usual folder, for trying the app without touching real connections.
pub fn data_folder() -> Result<PathBuf> {
    if let Some(folder) = env::var_os("SWALE_DATA_DIR") {
        return Ok(PathBuf::from(folder));
    }
    let home = env::home_dir().context(said!("The home folder is unknown"))?;
    Ok(platform::data_folder(&home))
}
