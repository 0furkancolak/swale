//! The records on the disk: one encrypted file with the values and one plain file about it without any, both only for
//! this user and, on a Mac, left out of Time Machine.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    str::FromStr as _,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use age::{pq, secrecy::ExposeSecret as _};
use anyhow::{Context as _, Result, bail};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};

use super::{CannotBeKept, KEPT_FOR, Kept, Loss, dropped::Renamed, record::RowCounts};
use crate::{
    connections::{data_folder, make_private_folder, write_private_file},
    db::Engine,
    guard::{self, Author, Change, Place},
    platform::{self, SECRET_STORE, THIS_COMPUTER},
    secrets::{self, Secret},
    settings,
    view::approval::visible,
};

const KEY_NAME: &str = "undo-key";
const RECORD: &str = "age";
const LISTING: &str = "json";
/// Not complete yet. Left over only after a crash, and then of no use.
const UNFINISHED: &str = "unfinished";

const GIGABYTE: u64 = 1024 * 1024 * 1024;
/// Never written to, whatever the limit is.
const STAYS_FREE: u64 = GIGABYTE;
/// How often the free space is looked at again while writing.
const BYTES_PER_LOOK: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Written before the commit. When it stays so, nobody knows yet whether the change happened.
    Sent,
    Done,
    Undone,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableName {
    pub schema: String,
    pub name: String,
}

/// What the list knows about a change. No values, because this is not encrypted.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    /// Milliseconds since 1970.
    pub time: u64,
    pub connection_id: String,
    pub database: String,
    /// The statements, without their values.
    pub statements: Vec<String>,
    /// None when Swale did not understand what the change touched.
    pub tables: Option<Vec<TableName>>,
    /// How many rows the change hit, as far as anyone knows.
    pub rows: Option<u64>,
    #[serde(default)]
    pub counts: RowCounts,
    pub proposed_by: String,
    pub state: State,
    /// False when the person accepted that there is no way back.
    pub is_kept: bool,
    /// The size of the record on the disk.
    #[serde(default)]
    pub bytes: u64,
    /// The changes that this one took back.
    #[serde(default)]
    pub undoes: Vec<String>,
    /// Written before the record, because what is dropped loses its name first.
    #[serde(default)]
    pub renamed: Option<Renamed>,
}

impl Entry {
    pub fn of_change(id: String, engine: Engine, place: &Place, change: &Change) -> Self {
        /// More would only make the list long.
        const MAX_STATEMENTS: usize = 20;
        let statements = change.statements.iter().take(MAX_STATEMENTS);
        Self {
            id,
            time: now_in_milliseconds(),
            connection_id: place.connection.id.clone(),
            database: place.database.clone(),
            statements: statements.map(|statement| guard::without_values(engine, statement)).collect(),
            tables: None,
            rows: change.rows,
            counts: RowCounts::default(),
            proposed_by: match &change.author {
                Author::Person => "person".to_owned(),
                Author::Assistant => "AI".to_owned(),
                Author::Client(name) => format!("{}, over MCP", visible(name)),
            },
            state: State::Sent,
            is_kept: false,
            bytes: 0,
            undoes: Vec::new(),
            renamed: None,
        }
    }

    pub fn until(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.time) + KEPT_FOR
    }

    /// Whether this run of Swale may still be waiting for the answer to its commit.
    pub fn may_be_on_its_way(&self, for_at_most: Duration) -> bool {
        let age = now_in_milliseconds().saturating_sub(self.time);
        is_from_this_run(&self.id) && Duration::from_millis(age) < for_at_most
    }

    pub fn is_from_other_running_program(&self) -> bool {
        is_from_other_running_program(&self.id)
    }

    fn is_over(&self) -> bool {
        self.until() <= SystemTime::now()
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    folder: PathBuf,
    limit: u64,
}

impl Store {
    pub fn open_default() -> Result<Self> {
        Ok(Self::in_folder(data_folder()?.join("undo"), settings::undo_gigabytes() * GIGABYTE))
    }

    pub fn in_folder(folder: PathBuf, limit: u64) -> Self {
        Self { folder, limit }
    }

    pub fn new_id() -> String {
        static LAST: AtomicU64 = AtomicU64::new(0);
        // Two changes in one millisecond still get different names, in the right order.
        let now = now_in_milliseconds();
        let before = LAST.try_update(Ordering::Relaxed, Ordering::Relaxed, |last| Some(now.max(last + 1)));
        format!("{:014}-{}", now.max(before.unwrap_or(0) + 1), std::process::id())
    }

    /// Newest first. Those older than seven days are left out, whether or not they were deleted yet.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for file in self.files()? {
            if file.extension().is_some_and(|ending| ending == LISTING) {
                let content = match fs::read(&file) {
                    // Another window or program deleted it since the folder was listed.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    content => {
                        content.with_context(|| said!("Could not read %{file}", file = file.display()))?
                    }
                };
                let entry: Entry = serde_json::from_slice(&content)
                    .with_context(|| said!("%{file} is damaged", file = file.display()))?;
                if !entry.is_over() {
                    entries.push(entry);
                }
            }
        }
        entries.sort_by(|one, other| other.id.cmp(&one.id));
        Ok(entries)
    }

    pub fn entry(&self, id: &str) -> Result<Entry> {
        let entry = self.entries()?.into_iter().find(|entry| entry.id == id);
        entry.context(said!("The record of this change is gone"))
    }

    pub fn write_entry(&self, entry: &Entry) -> Result<()> {
        self.prepare_folder()?;
        write_private_file(&self.file(&entry.id, LISTING), &serde_json::to_vec(entry)?)?;
        self.sync_folder()
    }

    pub fn set_state(&self, id: &str, state: State) -> Result<()> {
        let mut entry = self.entry(id)?;
        entry.state = state;
        self.write_entry(&entry)
    }

    /// For good. The encrypted file goes first, so no values stay behind when this fails halfway.
    pub fn delete(&self, id: &str) -> Result<()> {
        for ending in [RECORD, UNFINISHED, LISTING] {
            remove_if_there(&self.file(id, ending))?;
        }
        self.sync_folder()
    }

    /// Deletes what is older than seven days, and what a crash left unfinished. Returns how many records went.
    pub fn clean_up(&self) -> Result<usize> {
        let mut deleted = 0;
        for file in self.files()? {
            let ending = file.extension().and_then(|ending| ending.to_str()).unwrap_or_default();
            let id = file.file_stem().and_then(|name| name.to_str()).unwrap_or_default();
            if ending == UNFINISHED && !is_from_this_run(id) && !is_from_other_running_program(id) {
                remove_if_there(&file)?;
            }
            // The name begins with the time, so a damaged listing does not keep its record alive.
            let time: Option<u64> = id.split('-').next().and_then(|time| time.parse().ok());
            let is_over = time
                .is_some_and(|time| UNIX_EPOCH + Duration::from_millis(time) + KEPT_FOR <= SystemTime::now());
            if ending == LISTING && is_over {
                self.delete(id)?;
                deleted += 1;
            } else if ending == RECORD && (is_over || !self.file(id, LISTING).exists()) {
                remove_if_there(&file)?;
            }
        }
        Ok(deleted)
    }

    pub fn used_bytes(&self) -> Result<u64> {
        let sizes = self.files()?.into_iter().filter_map(|file| Some(fs::metadata(file).ok()?.len()));
        Ok(sizes.sum())
    }

    /// How much a new record may take.
    pub fn room(&self) -> Result<u64> {
        let left = self.limit.saturating_sub(self.used_bytes()?);
        Ok(left.min(self.free_beyond_reserve()?))
    }

    fn free_beyond_reserve(&self) -> Result<u64> {
        self.prepare_folder()?;
        let free = platform::free_space(&self.folder)
            .context(said!("Could not see how much of the disk is free"))?;
        Ok(free.saturating_sub(STAYS_FREE))
    }

    /// Starts a record. It counts for nothing until `Writer::finish`.
    pub fn write(&self, id: &str) -> Result<Writer> {
        self.prepare_folder()?;
        let recipient = key_or_new_one(&self.folder, KEY_NAME)?.to_public();
        let room = self.room()?;
        let path = self.file(id, UNFINISHED);
        let file = platform::private_file().write(true).create_new(true).open(&path);
        let file = file.with_context(|| said!("Could not write %{path}", path = path.display()))?;
        let limited = Limited { file, written: 0, room, next_look: BYTES_PER_LOOK, store: self.clone() };
        let recipients = std::iter::once(&recipient as &dyn age::Recipient);
        let encrypted = age::Encryptor::with_recipients(recipients)
            .context(said!("Could not encrypt the record"))?
            .wrap_output(limited)
            .map_err(describe)?;
        Ok(Writer {
            output: Some(GzEncoder::new(encrypted, Compression::fast())),
            store: self.clone(),
            id: id.to_owned(),
            path,
        })
    }

    pub fn is_complete(&self, id: &str) -> bool {
        self.file(id, RECORD).exists()
    }

    /// The lines of a finished record.
    pub fn read(&self, id: &str) -> Result<Reader> {
        let file = File::open(self.file(id, RECORD)).context(said!("The record of this change is gone"))?;
        Self::read_file(file)
    }

    fn read_file(file: File) -> Result<Reader> {
        let key = saved_key(KEY_NAME)?.with_context(|| {
            said!("The key of the undo records is gone from the %{store}", store = tr!(SECRET_STORE))
        })?;
        let decrypted = age::Decryptor::new_buffered(BufReader::new(file))
            .and_then(|decryptor| decryptor.decrypt(std::iter::once(&key as &dyn age::Identity)))
            .with_context(|| {
                tr!(
                    "The record of this change cannot be read with the key of %{computer}",
                    computer = tr!(THIS_COMPUTER)
                )
            })?;
        Ok(Reader { input: BufReader::new(GzDecoder::new(Box::new(decrypted))) })
    }

    fn file(&self, id: &str, ending: &str) -> PathBuf {
        self.folder.join(format!("{id}.{ending}"))
    }

    fn files(&self) -> Result<Vec<PathBuf>> {
        let found = match fs::read_dir(&self.folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            found => {
                found.with_context(|| said!("Could not read %{folder}", folder = self.folder.display()))?
            }
        };
        let mut files: Vec<PathBuf> = found.map(|file| Ok(file?.path())).collect::<io::Result<_>>()?;
        // The file that Windows locks lies here too, and is the only one without an ending.
        files.retain(|file| file.extension().is_some());
        Ok(files)
    }

    fn prepare_folder(&self) -> Result<()> {
        make_private_folder(&self.folder)?;
        platform::leave_out_of_backups(&self.folder)
            .context(said!("Could not keep the records out of Time Machine"))
    }

    /// Without this a file can lose its name when the power goes.
    fn sync_folder(&self) -> Result<()> {
        platform::sync_folder(&self.folder)
            .with_context(|| said!("Could not write to %{folder}", folder = self.folder.display()))
    }
}

/// Encrypts and compresses lines on their way to the disk.
pub struct Writer {
    /// None once it is finished.
    output: Option<GzEncoder<age::stream::StreamWriter<Limited>>>,
    store: Store,
    id: String,
    path: PathBuf,
}

impl Writer {
    pub fn line(&mut self, content: &impl Serialize) -> Result<()> {
        let output = self.output.as_mut().context(said!("The record is finished already"))?;
        serde_json::to_writer(&mut *output, content).map_err(|error| describe(error.into()))?;
        output.write_all(b"\n").map_err(describe)
    }

    /// For lines that are only needed until the record itself is written. They are gone from the disk with the reader.
    pub fn read_back(mut self) -> Result<Reader> {
        let output = self.output.take().context(said!("The record is finished already"))?;
        output.finish().and_then(|encrypted| encrypted.finish()).map_err(describe)?;
        // Opened before the name goes away, which `drop` sees to.
        Store::read_file(File::open(&self.path).context(said!("Could not read the old rows again"))?)
    }

    /// Everything is on the disk when this returns, and the entry beside it says `Sent`.
    pub fn finish(mut self, mut entry: Entry) -> Result<Kept> {
        let output = self.output.take().context(said!("The record is finished already"))?;
        let limited = output.finish().and_then(|encrypted| encrypted.finish()).map_err(describe)?;
        limited.file.sync_all().context(said!("Could not write the record to the disk"))?;
        fs::rename(&self.path, self.store.file(&self.id, RECORD))
            .context(said!("Could not name the record"))?;
        entry.bytes = limited.written;
        self.store.write_entry(&entry)?;
        Ok(Kept { id: self.id.clone() })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Nothing is there any more after `finish`, which gave it another name.
        _ = fs::remove_file(&self.path);
    }
}

/// For what a program writes. It comes after the lines.
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.output.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Reader {
    input: BufReader<GzDecoder<Box<dyn Read + Send>>>,
}

/// What is left behind the lines that were read.
impl Read for Reader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.input.read(bytes)
    }
}

impl Reader {
    /// None at the end.
    pub fn line<T: for<'de> Deserialize<'de>>(&mut self) -> Result<Option<T>> {
        let mut line = Vec::new();
        self.input.read_until(b'\n', &mut line).context(said!("The record of this change is damaged"))?;
        if line.is_empty() {
            return Ok(None);
        }
        // The parser's error could repeat a value.
        serde_json::from_slice(&line)
            .map(Some)
            .or_else(|_| bail!(said!("The record of this change is damaged")))
    }
}

/// Stops before the limit is passed or the disk is full.
struct Limited {
    file: File,
    written: u64,
    room: u64,
    next_look: u64,
    store: Store,
}

impl Write for Limited {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let after = self.written + bytes.len() as u64;
        if after > self.room {
            return Err(io::Error::other(no_room(self.room)));
        }
        if after > self.next_look {
            self.next_look = after + BYTES_PER_LOOK;
            if self.store.free_beyond_reserve().unwrap_or(0) < BYTES_PER_LOOK {
                return Err(io::Error::other(no_room(self.written)));
            }
        }
        let written = self.file.write(bytes)?;
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn no_room(room: u64) -> CannotBeKept {
    let reason = tr!("The old state takes more than the %{room} that are left for it.", room = size(room));
    CannotBeKept(Loss { reason, lost: Vec::new(), needs_room: true })
}

/// Such as "1.5 GB".
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["bytes", "KB", "MB", "GB"];
    let mut amount = bytes as f64;
    let mut unit = UNITS[0];
    for larger in &UNITS[1..] {
        if amount < 1024. {
            break;
        }
        amount /= 1024.;
        unit = larger;
    }
    if unit == UNITS[0] { tr!("%{bytes} bytes", bytes) } else { format!("{amount:.1} {unit}") }
}

/// Finds the limit again, which went through writers that only know their own errors.
pub(super) fn describe(error: io::Error) -> anyhow::Error {
    if error.get_ref().is_some_and(|inner| inner.is::<CannotBeKept>())
        && let Some(inner) = error.into_inner()
        && let Ok(limit) = inner.downcast::<CannotBeKept>()
    {
        return anyhow::Error::new(*limit);
    }
    CannotBeKept::because(tr!("The record could not be written to the disk.")).into()
}

fn saved_key(name: &str) -> Result<Option<pq::Identity>> {
    let Some(saved) = secrets::read_item(name)? else { return Ok(None) };
    let key = pq::Identity::from_str(saved.expose()).map_err(|_| {
        anyhow::anyhow!(said!(
            "The key of the undo records in the %{store} is damaged",
            store = tr!(SECRET_STORE)
        ))
    })?;
    Ok(Some(key))
}

/// Made on this computer when the first record is written, and never leaves its keychain.
///
/// Two first records at once must not make two keys, or the older one could never be read. The folder is
/// locked against another Swale, and the rest against other changes of this one.
fn key_or_new_one(folder: &Path, name: &str) -> Result<pq::Identity> {
    if let Some(key) = saved_key(name)? {
        return Ok(key);
    }
    static MAKING: Mutex<()> = Mutex::new(());
    let _only_change = MAKING.lock().unwrap_or_else(PoisonError::into_inner);
    let only_program =
        platform::lockable(folder).context(said!("Could not open the folder of the records"))?;
    only_program.lock().context(said!("Could not wait for another Swale"))?;
    if let Some(key) = saved_key(name)? {
        return Ok(key);
    }
    let key = pq::Identity::generate();
    secrets::write_item(name, &Secret::new(key.to_string().expose_secret().to_owned()))?;
    Ok(key)
}

fn remove_if_there(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| said!("Could not delete %{file}", file = file.display()))
        }
        _ => Ok(()),
    }
}

/// Whether another Swale that is still running made it.
fn is_from_other_running_program(id: &str) -> bool {
    // shortcut: a later program can have the same number, upgrade to a lock file when that ever delays somebody.
    let program = id.rsplit('-').next().and_then(|number| number.parse().ok());
    !is_from_this_run(id) && program.is_some_and(platform::is_running)
}

fn is_from_this_run(id: &str) -> bool {
    id.rsplit('-').next() == Some(std::process::id().to_string().as_str())
}

pub fn now_in_milliseconds() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(now.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(all(test, feature = "driver"))]
mod tests {
    use super::*;

    const PLENTY: u64 = 1024 * 1024;

    fn store(name: &str, limit: u64) -> Store {
        secrets::keep_in_memory();
        let folder = std::env::temp_dir().join(format!("swale-undo-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&folder);
        Store::in_folder(folder, limit)
    }

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            time: now_in_milliseconds(),
            connection_id: "1".into(),
            database: "shop".into(),
            statements: vec!["DELETE FROM orders WHERE id = ?".into()],
            tables: None,
            rows: Some(1),
            counts: RowCounts::default(),
            proposed_by: "person".into(),
            state: State::Sent,
            is_kept: true,
            bytes: 0,
            undoes: vec![],
            renamed: None,
        }
    }

    #[test]
    fn a_record_comes_back_and_no_file_shows_its_values() {
        let store = store("values", PLENTY);
        let id = Store::new_id();
        let mut writer = store.write(&id).unwrap();
        writer.line(&["a secret value", "ğ\n"]).unwrap();
        writer.finish(entry(&id)).unwrap();

        let mut reader = store.read(&id).unwrap();
        assert_eq!(reader.line::<Vec<String>>().unwrap().unwrap(), ["a secret value", "ğ\n"]);
        assert!(reader.line::<Vec<String>>().unwrap().is_none());
        assert_eq!(store.entries().unwrap()[0].state, State::Sent);
        for file in store.files().unwrap() {
            let content = fs::read(&file).unwrap();
            assert!(!content.windows(6).any(|part| part == b"secret"), "{}", file.display());
        }
        #[cfg(target_os = "macos")]
        {
            let excluded = std::process::Command::new("tmutil").arg("isexcluded").arg(&store.folder).output();
            let excluded = String::from_utf8(excluded.unwrap().stdout).unwrap();
            assert!(excluded.contains("[Excluded]"), "{excluded}");
        }

        store.delete(&id).unwrap();
        assert!(store.files().unwrap().is_empty());
    }

    #[test]
    fn first_records_at_the_same_time_share_one_key() {
        let store = store("key", PLENTY);
        store.prepare_folder().unwrap();
        let make = || key_or_new_one(&store.folder, "undo-key-of-a-test").unwrap().to_public().to_string();
        let keys: Vec<String> = std::thread::scope(|scope| {
            let makers: Vec<_> = (0..8).map(|_| scope.spawn(make)).collect();
            makers.into_iter().map(|maker| maker.join().unwrap()).collect()
        });
        assert!(keys.iter().all(|key| *key == keys[0]));
    }

    #[test]
    fn a_full_store_refuses_and_leaves_nothing_behind() {
        let store = store("full", 2_000);
        let id = Store::new_id();
        let mut writer = store.write(&id).unwrap();
        // Hashes do not compress.
        let mut failed = None;
        for number in 0..10_000 {
            use sha2::Digest as _;
            let noise = format!("{:?}", sha2::Sha256::digest(format!("{number}")));
            if let Err(error) = writer.line(&noise) {
                failed = Some(error);
                break;
            }
        }
        let error = failed.unwrap_or_else(|| writer.finish(entry(&id)).unwrap_err());
        assert!(error.is::<CannotBeKept>(), "{error:#}");
        assert!(store.entries().unwrap().is_empty());
        assert!(store.files().unwrap().iter().all(|file| !file.ends_with(RECORD)));
    }

    #[test]
    fn a_week_is_the_end_of_a_record() {
        let store = store("week", PLENTY);
        let eight_days = Duration::from_secs(8 * 24 * 60 * 60);
        let old_time = now_in_milliseconds() - eight_days.as_millis() as u64;
        let old_id = format!("{old_time:014}-1");
        store.write(&old_id).unwrap().finish(Entry { time: old_time, ..entry(&old_id) }).unwrap();
        let new_id = Store::new_id();
        store.write(&new_id).unwrap().finish(entry(&new_id)).unwrap();
        assert_eq!(store.entries().unwrap().len(), 1, "an old one is not listed");
        assert_eq!(store.clean_up().unwrap(), 1);
        assert_eq!(store.files().unwrap().len(), 2, "the record and the listing of the new one");

        // What a change writes at this moment stays, and what a crash left goes.
        let being_written = store.write(&format!("changing-{}", Store::new_id())).unwrap();
        fs::write(store.file("changing-00000000000001-999999", UNFINISHED), "").unwrap();
        store.clean_up().unwrap();
        assert_eq!(store.files().unwrap().len(), 3);
        being_written.read_back().unwrap();
    }
}
