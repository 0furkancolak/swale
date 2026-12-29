//! Connections with their secrets in one encrypted file, for another Mac or after a wiped one. The file is made
//! with `age` and a passphrase, and there is no way to write one without. `docs/SAFETY.md` has the rules.

use std::{fs, io::Write as _, path::Path};

use age::{scrypt, secrecy::SecretString};
use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    connections::{ClientAccess, Connection},
    platform,
    secrets::{self, Credentials, Secret},
};

/// Whoever gets the file can try passphrases for years, so a short one is no protection.
pub const MIN_PASSPHRASE_CHARS: usize = 12;
const VERSION: u32 = 1;
/// Each step doubles the time and memory of one try. 18 takes about a second and 256 MB. Tests take less.
const WORK_FACTOR: u8 = if cfg!(debug_assertions) { 10 } else { 18 };
/// A file that asks for more could stop the Mac.
const MAX_WORK_FACTOR: u8 = 20;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// A connection with everything secret about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub connection: Connection,
    pub credentials: Credentials,
}

#[derive(Serialize, Deserialize)]
struct SavedEntry {
    connection: Connection,
    password: Option<String>,
    options: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize)]
struct Content {
    version: u32,
    entries: Vec<SavedEntry>,
}

impl SavedEntry {
    fn of(entry: &Entry) -> Self {
        let options = entry.credentials.options.iter();
        Self {
            connection: entry.connection.clone(),
            password: entry.credentials.password.as_ref().map(|password| password.expose().to_owned()),
            options: options.map(|(name, value)| (name.clone(), value.expose().to_owned())).collect(),
        }
    }

    /// Moves the texts into types that wipe them.
    fn into_entry(self) -> Result<Entry> {
        let options = self.options.into_iter().map(|(name, value)| (name, Secret::new(value))).collect();
        let credentials = Credentials { password: self.password.map(Secret::new), options };
        // It names the item in the keychain, so a file must not be able to name another one, such as the Claude key.
        let is_own_id = |id: &str| id.len() >= 12 && id.chars().all(|digit| digit.is_ascii_hexdigit());
        ensure!(is_own_id(&self.connection.id), said!("A connection in it is damaged"));
        ensure!(!secrets::is_in_url(&self.connection.url), said!("A URL in it contains a password"));
        // What was allowed on one computer is not allowed on another.
        let connection = Connection {
            client_access: ClientAccess::Nothing,
            allows_plain_password: false,
            is_in_icloud: false,
            ..self.connection
        };
        Ok(Entry { connection, credentials })
    }
}

/// The text of one entry, only for a place that is encrypted.
pub fn entry_to_text(entry: &Entry) -> Result<Secret> {
    let saved = SavedEntry::of(entry);
    let text = serde_json::to_string(&saved)?;
    drop(saved.into_entry());
    Ok(Secret::new(text))
}

pub fn entry_from_text(text: &str) -> Result<Entry> {
    // The parser's error could repeat a part of it.
    let saved: SavedEntry =
        serde_json::from_str(text).map_err(|_| anyhow::anyhow!(said!("The saved connection is damaged")))?;
    saved.into_entry()
}

/// Reads the secrets of each connection. Blocks while the keychain asks the person.
pub fn collect(connections: &[Connection]) -> Result<Vec<Entry>> {
    let entry = |connection: &Connection| {
        let credentials = secrets::load(connection)
            .with_context(|| said!("%{connection} was not read", connection = connection.name))?;
        Ok(Entry { connection: connection.clone(), credentials })
    };
    connections.iter().map(entry).collect()
}

pub fn encrypt(entries: &[Entry], passphrase: &Secret) -> Result<Vec<u8>> {
    ensure!(
        passphrase.expose().chars().count() >= MIN_PASSPHRASE_CHARS,
        said!("The passphrase needs at least %{shortest} characters", shortest = MIN_PASSPHRASE_CHARS)
    );
    let content = Content { version: VERSION, entries: entries.iter().map(SavedEntry::of).collect() };
    let text = Zeroizing::new(serde_json::to_vec(&content)?);
    for entry in content.entries {
        drop(entry.into_entry());
    }
    let mut recipient = scrypt::Recipient::new(SecretString::from(passphrase.expose().to_owned()));
    recipient.set_work_factor(WORK_FACTOR);
    age::encrypt(&recipient, &text).context(said!("Could not encrypt the connections"))
}

/// Fails for a wrong passphrase and for a file that was changed, before anything in it is used.
pub fn decrypt(file: &[u8], passphrase: &Secret) -> Result<Vec<Entry>> {
    let mut identity = scrypt::Identity::new(SecretString::from(passphrase.expose().to_owned()));
    identity.set_max_work_factor(MAX_WORK_FACTOR);
    let text = age::decrypt(&identity, file).map(Zeroizing::new).map_err(|error| match error {
        age::DecryptError::InvalidHeader | age::DecryptError::UnknownFormat => {
            anyhow::anyhow!(said!("This is not a backup of Swale"))
        }
        _ => anyhow::anyhow!(said!("The passphrase is wrong, or the file was changed")),
    })?;
    let content: Content = serde_json::from_slice(&text)
        .map_err(|_| anyhow::anyhow!(said!("The content of the backup is damaged")))?;
    ensure!(content.version == VERSION, said!("This backup was made by a newer version of Swale"));
    content.entries.into_iter().map(SavedEntry::into_entry).collect()
}

pub fn read_file(path: &Path) -> Result<Vec<u8>> {
    let could_not_read = || tr!("Could not read %{path}", path = path.display());
    let size = fs::metadata(path).with_context(could_not_read)?.len();
    ensure!(size <= MAX_FILE_BYTES, said!("This is not a backup of Swale"));
    fs::read(path).with_context(could_not_read)
}

/// The person chose the place, so the folder stays as it is. The save panel has asked about a file that is there.
pub fn write_file(path: &Path, content: &[u8]) -> Result<()> {
    let could_not_save = || tr!("Could not save %{path}", path = path.display());
    let mut new_name = path.file_name().with_context(could_not_save)?.to_owned();
    new_name.push(".new");
    let new_file = path.with_file_name(new_name);
    let mut file =
        platform::private_file().write(true).create_new(true).open(&new_file).with_context(could_not_save)?;
    let written = file.write_all(content).and_then(|()| file.sync_all());
    let saved = written.and_then(|()| fs::rename(&new_file, path));
    if saved.is_err() {
        _ = fs::remove_file(&new_file);
    }
    saved.with_context(could_not_save)
}

// Taking entries over

/// What an entry would do to the saved connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// It is not here yet.
    Adds,
    /// The same connection is here with other details, which would be lost. Only after a yes.
    Replaces,
}

pub fn effect_of(entry: &Entry, saved: &[Connection]) -> Effect {
    let is_here = saved.iter().any(|connection| connection.id == entry.connection.id);
    if is_here { Effect::Replaces } else { Effect::Adds }
}

/// Saves the secrets of the chosen entries, and gives their connections, which the caller has to add to the list or
/// put in the place of the ones with the same id. Blocks while the keychain asks the person.
pub fn take_over(chosen: Vec<Entry>) -> Result<Vec<Connection>> {
    let take = |entry: Entry| {
        secrets::save(&entry.connection, &entry.credentials)
            .with_context(|| said!("%{connection} was not saved", connection = entry.connection.name))?;
        Ok(entry.connection)
    };
    chosen.into_iter().map(take).collect()
}
