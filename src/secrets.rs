//! Passwords, keys and tokens. They live in the system keychain and nowhere else, and this is the only file that
//! talks to it.
//!
//! What the keychain does here: macOS gives an item only to the build of Swale that saved it. Without a signing
//! identity every new build is another program to it, and then it asks the person. On Windows the keychain is the
//! Credential Manager, which gives an item to every program of the same person. `docs/SAFETY.md` says what this does
//! not protect against.

#[cfg(any(windows, test))]
mod parts;

use std::fmt;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    certificates, connection_url,
    connections::{Connection, is_on_this_computer},
    platform::SECRET_STORE,
};

const KEYCHAIN_SERVICE: &str = "Swale";

/// Text that must not be seen. It has no `Display` and no `Serialize`, `Debug` hides it, and it is overwritten in
/// memory when it is dropped. Drivers make copies that this does not reach.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(text: String) -> Self {
        Self(Zeroizing::new(text))
    }

    /// Only for handing it to a driver or the keychain. Never for a message.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("Secret")
    }
}

/// Everything secret about one connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    pub password: Option<Secret>,
    /// Options of the URL that are as secret as the password, such as `sslpassword`.
    pub options: Vec<(String, Secret)>,
}

/// Whether an option of a URL holds something secret. In doubt it does: the keychain keeps anything.
pub fn is_secret_option(name: &str) -> bool {
    const PARTS: [&str; 9] = [
        "pass",
        "pwd",
        "secret",
        "token",
        "apikey",
        "privatekey",
        "credential",
        "signature",
        "authmechanismprop",
    ];
    let name: String = name.to_lowercase().chars().filter(|character| character.is_alphanumeric()).collect();
    PARTS.iter().any(|part| name.contains(part)) || ["key", "auth", "sig"].contains(&name.as_str())
}

/// Takes everything secret out of a URL. A text that is no URL has nothing that can be taken out, so it fails.
pub fn split_url(url: &str) -> Result<(String, Credentials)> {
    // The parser's error does not repeat the text.
    let mut url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
    let refused = |()| anyhow::anyhow!(said!("This is not a valid connection URL"));
    let password = url.password().filter(|password| !password.is_empty()).map(percent_decode);
    if url.password().is_some() {
        url.set_password(None).map_err(refused)?;
    }
    let (secret, plain): (Vec<_>, Vec<_>) =
        url.query_pairs().into_owned().partition(|(name, value)| connection_url::is_secret(name, value));
    if !secret.is_empty() {
        url.set_query(None);
        if !plain.is_empty() {
            url.query_pairs_mut().extend_pairs(plain);
        }
    }
    let options = secret.into_iter().map(|(name, value)| (name, Secret::new(value))).collect();
    Ok((url.into(), Credentials { password: password.map(Secret::new), options }))
}

/// Whether a URL that is about to be written to a file has something secret in it.
pub fn is_in_url(url: &str) -> bool {
    match split_url(url) {
        Ok((_, credentials)) => credentials.password.is_some() || !credentials.options.is_empty(),
        // Nobody knows what is in it.
        Err(_) => url.contains('@') || url.contains('?'),
    }
}

/// The URL for the driver, with the secret options back in it. The password goes to the driver apart.
pub fn url_for_driver(url: &str, credentials: &Credentials) -> Result<Secret> {
    let mut url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
    for (name, value) in &credentials.options {
        url.query_pairs_mut().append_pair(name, value.expose());
    }
    Ok(Secret::new(url.into()))
}

/// The error for a password that would travel in the open. The person can allow it for that connection.
#[derive(Debug)]
pub struct NeedsEncryption;

impl fmt::Display for NeedsEncryption {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(
            &tr!("The password was not sent, because this server is on another computer and the connection does not \
             require TLS. Require TLS, use a tunnel, or allow this for the connection"),
        )
    }
}

impl std::error::Error for NeedsEncryption {}

/// Whether the connection goes through a tunnel that Swale itself opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsTunnelled {
    Yes,
    No,
}

/// Call it before anything is sent.
pub fn check_encryption(
    connection: &Connection,
    credentials: &Credentials,
    is_tunnelled: IsTunnelled,
) -> Result<()> {
    let has_secret = credentials.password.is_some() || !credentials.options.is_empty();
    let requires_tls = connection_url::parse(&connection.url).is_some_and(|pasted| pasted.url.requires_tls);
    let is_safe = !has_secret
        || requires_tls
        || is_tunnelled == IsTunnelled::Yes
        || connection.allows_plain_password
        || is_on_this_computer(&connection.url);
    if !is_safe {
        bail!(NeedsEncryption);
    }
    Ok(())
}

/// Takes what is secret out of a message, for errors that repeat what a driver was given.
pub fn hide_in(message: &str, credentials: &Credentials) -> String {
    let secrets = credentials.password.iter().chain(credentials.options.iter().map(|(_, value)| value));
    let mut message = message.to_owned();
    for secret in secrets.filter(|secret| !secret.is_empty()) {
        let encoded: String = url::form_urlencoded::byte_serialize(secret.expose().as_bytes()).collect();
        message = message.replace(secret.expose(), "[hidden]").replace(&encoded, "[hidden]");
    }
    message
}

/// The error of a driver without anything secret that the URL or the password held.
pub fn hide_in_error(error: anyhow::Error, url: &str, password: Option<&str>) -> anyhow::Error {
    let mut secret = Url::parse(url).map(|url| secret_parts(&url)).unwrap_or_default();
    secret.extend(password.map(|password| Secret::new(password.to_owned())));
    let options = secret.into_iter().map(|value| (String::new(), value)).collect();
    let message = format!("{error:#}");
    let hidden = hide_in(&message, &Credentials { password: None, options });
    if hidden == message { error } else { anyhow::anyhow!("{hidden}") }
}

/// Everything that could be secret. An option with an unknown name can be a password that was typed wrongly.
fn secret_parts(url: &Url) -> Vec<Secret> {
    const PLAIN_VALUES: [&str; 8] =
        ["true", "false", "require", "prefer", "disable", "disabled", "required", "admin"];
    let options = url.query_pairs().map(|(_, value)| value.into_owned());
    let options = options.filter(|value| !PLAIN_VALUES.contains(&value.to_lowercase().as_str()));
    options
        .chain(url.password().map(percent_decode))
        .filter(|value| !value.is_empty())
        .map(Secret::new)
        .collect()
}

fn percent_decode(encoded: &str) -> String {
    // A form value decodes "+" as a space, which the parts of a URL before the query do not.
    let form_value = format!("value={}", encoded.replace('+', "%2B").replace('&', "%26"));
    let decoded = url::form_urlencoded::parse(form_value.as_bytes()).next();
    decoded.map(|(_, value)| value.into_owned()).unwrap_or_default()
}

// The keychain. All of this blocks while it asks the person for permission.

/// What one item of the keychain holds. Everything of a connection is in one, so macOS asks once at most.
#[derive(Serialize, Deserialize)]
struct Item {
    /// Whom these secrets are for. Without it, a program that can only change `connections.json` could put its own
    /// address there and wait for the password.
    server: SavedServer,
    password: Option<String>,
    options: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
struct SavedServer {
    host: String,
    port: u16,
    requires_tls: bool,
    /// The way there. A program could otherwise send the password through a server of its own.
    #[serde(default)]
    ssh_server: String,
    /// Who else than macOS may sign its certificate. That could be the other program too.
    #[serde(default)]
    authority: String,
}

impl SavedServer {
    fn of(connection: &Connection) -> Option<Self> {
        let url = connection_url::parse(&connection.url)?.url;
        let port = url.port.unwrap_or(url.product.default_port());
        Some(Self {
            host: url.host.to_lowercase(),
            port,
            requires_tls: url.requires_tls,
            ssh_server: connection.ssh_server.clone(),
            authority: certificates::authority(&url).to_owned(),
        })
    }

    /// Turning TLS on is fine, turning it off is not.
    fn allows(&self, now: &Self) -> bool {
        self.host == now.host
            && self.port == now.port
            && self.ssh_server == now.ssh_server
            && (now.authority.is_empty() || self.authority == now.authority)
            && (now.requires_tls || !self.requires_tls)
    }
}

/// Items start with this. The ones of older versions are only the password.
const ITEM_MARK: &str = "swale:1:";

/// The secrets of a connection. Fails when they were saved for another server.
pub fn load(connection: &Connection) -> Result<Credentials> {
    if has_none(connection) {
        return Ok(Credentials::default());
    }
    let Some(content) = read_item(&connection.id)? else { return Ok(Credentials::default()) };
    let Some(item) = parse_item(&content)? else {
        // From an older version. From now on it belongs to this server.
        let credentials = Credentials { password: Some(content), options: Vec::new() };
        save(connection, &credentials)?;
        return Ok(credentials);
    };
    if !SavedServer::of(connection).is_some_and(|now| item.server.allows(&now)) {
        bail!(said!(
            "The saved password belongs to another server or needs TLS, so it was not sent. Edit the connection \
             and type the password again"
        ));
    }
    Ok(item.into_credentials())
}

/// Replaces everything that was saved for this connection.
pub fn save(connection: &Connection, credentials: &Credentials) -> Result<()> {
    if has_none(connection) {
        return Ok(());
    }
    if credentials.password.is_none() && credentials.options.is_empty() {
        return delete(&connection.id);
    }
    let options = credentials.options.iter();
    let item = Item {
        server: SavedServer::of(connection).context(said!("This is not a valid connection URL"))?,
        password: credentials.password.as_ref().map(|password| password.expose().to_owned()),
        options: options.map(|(name, value)| (name.clone(), value.expose().to_owned())).collect(),
    };
    let content = Zeroizing::new(serde_json::to_string(&item)?);
    // Moves the texts into types that wipe them.
    drop(item.into_credentials());
    write_item(&connection.id, &Secret::new(format!("{ITEM_MARK}{}", *content)))
}

pub fn delete(connection_id: &str) -> Result<()> {
    delete_item(connection_id)
}

/// A file has no login, so the keychain is left alone.
fn has_none(connection: &Connection) -> bool {
    connection_url::parse(&connection.url).is_some_and(|pasted| pasted.url.product.engine().is_file())
}

/// None for the item of an older version.
fn parse_item(content: &Secret) -> Result<Option<Item>> {
    let Some(item) = content.expose().strip_prefix(ITEM_MARK) else { return Ok(None) };
    // The parser's error could repeat a part of it.
    let item = serde_json::from_str(item).map_err(|_| {
        anyhow::anyhow!(said!("The entry in the %{store} is damaged", store = tr!(SECRET_STORE)))
    })?;
    Ok(Some(item))
}

impl Item {
    fn into_credentials(self) -> Credentials {
        let options = self.options.into_iter().map(|(name, value)| (name, Secret::new(value))).collect();
        Credentials { password: self.password.map(Secret::new), options }
    }
}

pub fn read_item(name: &str) -> Result<Option<Secret>> {
    #[cfg(all(feature = "driver", debug_assertions))]
    if let Some(items) = &*in_memory() {
        return Ok(items.get(name).cloned());
    }
    keychain::read(name)
        .with_context(|| said!("Could not read the password from the %{store}", store = tr!(SECRET_STORE)))
}

pub fn write_item(name: &str, secret: &Secret) -> Result<()> {
    #[cfg(all(feature = "driver", debug_assertions))]
    if let Some(items) = &mut *in_memory() {
        items.insert(name.to_owned(), secret.clone());
        return Ok(());
    }
    keychain::write(name, secret)
        .with_context(|| said!("Could not save it in the %{store}", store = tr!(SECRET_STORE)))
}

pub fn delete_item(name: &str) -> Result<()> {
    #[cfg(all(feature = "driver", debug_assertions))]
    if let Some(items) = &mut *in_memory() {
        items.remove(name);
        return Ok(());
    }
    keychain::delete(name)
        .with_context(|| said!("Could not delete it from the %{store}", store = tr!(SECRET_STORE)))
}

#[cfg(not(windows))]
mod keychain {
    use super::*;

    pub fn read(name: &str) -> Result<Option<Secret>> {
        match entry(name)?.get_password() {
            Ok(password) => Ok(Some(Secret::new(password))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => bail!(explain(&error)),
        }
    }

    pub fn write(name: &str, secret: &Secret) -> Result<()> {
        entry(name)?.set_password(secret.expose()).map_err(|error| anyhow::anyhow!(explain(&error)))
    }

    pub fn delete(name: &str) -> Result<()> {
        match entry(name)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => bail!(explain(&error)),
        }
    }

    fn entry(name: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(KEYCHAIN_SERVICE, name).map_err(|error| anyhow::anyhow!(explain(&error)))
    }
}

#[cfg(windows)]
mod keychain {
    use super::{parts::Entries, *};

    pub fn read(name: &str) -> Result<Option<Secret>> {
        parts::read(&CredentialManager, name)
    }

    pub fn write(name: &str, secret: &Secret) -> Result<()> {
        parts::write(&CredentialManager, name, secret)
    }

    pub fn delete(name: &str) -> Result<()> {
        parts::delete(&CredentialManager, name)
    }

    struct CredentialManager;

    impl Entries for CredentialManager {
        fn read(&self, name: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
            match entry(name)?.get_secret() {
                Ok(content) => Ok(Some(Zeroizing::new(content))),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => bail!(explain(&error)),
            }
        }

        fn write(&self, name: &str, content: &[u8]) -> Result<()> {
            entry(name)?.set_secret(content).map_err(|error| anyhow::anyhow!(explain(&error)))
        }

        fn delete(&self, name: &str) -> Result<()> {
            match entry(name)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => bail!(explain(&error)),
            }
        }
    }

    fn entry(name: &str) -> Result<keyring_core::Entry> {
        // It sets up the store on its first call.
        if let Err(error) = keyring::Entry::store_status() {
            bail!(explain(error));
        }
        // Otherwise Windows may copy it to the other computers of a company's domain.
        let stays_here = std::collections::HashMap::from([("persistence", "Local")]);
        keyring_core::Entry::new_with_modifiers(KEYCHAIN_SERVICE, name, &stays_here)
            .map_err(|error| anyhow::anyhow!(explain(&error)))
    }
}

/// Some of them carry the bytes of the password, so the error itself is never shown or kept.
fn explain(error: &keyring::Error) -> String {
    match error {
        keyring::Error::BadEncoding(_) | keyring::Error::BadDataFormat(..) => {
            tr!("it is not text")
        }
        keyring::Error::NoStorageAccess(cause) | keyring::Error::PlatformFailure(cause) => cause.to_string(),
        _ => tr!("the system refused"),
    }
}

#[cfg(all(feature = "driver", debug_assertions))]
type Items = std::collections::HashMap<String, Secret>;

#[cfg(all(feature = "driver", debug_assertions))]
static IN_MEMORY: std::sync::Mutex<Option<Items>> = std::sync::Mutex::new(None);

#[cfg(all(feature = "driver", debug_assertions))]
fn in_memory() -> std::sync::MutexGuard<'static, Option<Items>> {
    IN_MEMORY.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// For tests: from now on this process never touches the keychain of whoever runs it.
#[cfg(all(feature = "driver", debug_assertions))]
pub fn keep_in_memory() {
    in_memory().get_or_insert_default();
}
