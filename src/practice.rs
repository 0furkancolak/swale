//! Practice databases: SQLite files that Swale makes in a folder of its own, for trying things out. They can
//! be emptied and thrown away, so `holds` decides carefully which files count.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};

use crate::{
    connection_url::ConnectionUrl,
    connections::{Connection, Environment, data_folder, make_private_folder},
    platform,
};

const SAMPLE_SHOP: &str = include_str!("practice/shop.sql");
/// Files that SQLite may leave next to a database.
const COMPANIONS: [&str; 3] = ["-journal", "-wal", "-shm"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contents {
    Nothing,
    SampleShop,
}

fn folder() -> Result<PathBuf> {
    Ok(data_folder()?.join("practice"))
}

/// Whether the file is a practice database right now. Follows links, so one in the folder does not make a file
/// elsewhere count. Ask again before every use, because a file can be moved.
pub fn holds(path: &Path) -> bool {
    is_in_practice_folder(path).unwrap_or(false)
}

fn is_in_practice_folder(path: &Path) -> Result<bool> {
    let folder = folder()?;
    // Such a link would turn every file of another folder into a practice database.
    if fs::symlink_metadata(&folder)?.is_symlink() {
        return Ok(false);
    }
    let real_path = fs::canonicalize(path)?;
    let file = fs::metadata(&real_path)?;
    // A second name on the disk could belong to somebody's real data.
    let has_one_name = || platform::has_one_name(&real_path);
    Ok(file.is_file() && has_one_name()? && real_path.parent() == Some(&*fs::canonicalize(folder)?))
}

/// The path of the file of a practice database. None for every other connection.
pub fn path_of(connection_url: &str) -> Option<PathBuf> {
    let url = crate::connection_url::parse(connection_url)?.url;
    let path = PathBuf::from(url.database);
    (url.product.engine().is_file() && holds(&path)).then_some(path)
}

/// Such as "Practice 2" when "Practice" is taken.
pub fn free_name(wanted: &str, connections: &[Connection]) -> String {
    let is_free = |name: &String| !connections.iter().any(|connection| connection.name == *name);
    numbered(wanted).find(is_free).unwrap_or_default()
}

/// "Practice", "Practice 2", "Practice 3" and so on.
fn numbered(name: &str) -> impl Iterator<Item = String> {
    let first = std::iter::once(name.to_owned());
    first.chain((2..).map(move |number: u32| format!("{name} {number}")))
}

/// Makes the file of a new practice database.
pub fn create(name: &str, contents: Contents) -> Result<Connection> {
    let path = new_file(name)?;
    let filled = match contents {
        // SQLite takes an empty file for an empty database.
        Contents::Nothing => Ok(()),
        Contents::SampleShop => fill_with_shop(&path),
    };
    connection_or_no_file(name, path, filled)
}

/// Copies a practice database as it is now, also while it is open.
pub fn duplicate(source: &Path, name: &str) -> Result<Connection> {
    ensure!(holds(source), said!("This is not a practice database"));
    let path = new_file(name)?;
    let copied = copy_database(source, &path);
    connection_or_no_file(name, path, copied)
}

fn connection_or_no_file(name: &str, path: PathBuf, filled: Result<()>) -> Result<Connection> {
    if let Err(error) = filled {
        _ = fs::remove_file(&path);
        return Err(error);
    }
    let url =
        ConnectionUrl::of_file(&path).context(said!("The path of the data folder is not readable text"))?;
    // Nothing in it is worth protecting, also when nobody asks whether it is a practice database.
    let environment = Some(Environment::Development);
    Ok(Connection { environment, ..Connection::new(name.to_owned(), url.to_url()?) })
}

/// Never takes the place of a file that is there.
fn new_file(name: &str) -> Result<PathBuf> {
    let folder = folder()?;
    make_private_folder(&folder)?;
    let is_plain = |character: char| character.is_alphanumeric() || " -_".contains(character);
    let file_name: String =
        name.chars().map(|character| if is_plain(character) { character } else { '_' }).take(60).collect();
    for file_name in numbered(file_name.trim()) {
        let path = folder.join(format!("{file_name}.db"));
        match platform::private_file().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| said!("Could not make %{path}", path = path.display()));
            }
        }
    }
    bail!(said!("There is no free file name for %{name}", name))
}

fn fill_with_shop(path: &Path) -> Result<()> {
    let database = rusqlite::Connection::open(path)?;
    Ok(database.execute_batch(SAMPLE_SHOP)?)
}

fn copy_database(source: &Path, target: &Path) -> Result<()> {
    let target = target.to_str().context(said!("The path of the data folder is not readable text"))?;
    let database = rusqlite::Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    database.execute("VACUUM INTO ?1", [target])?;
    Ok(())
}

/// Puts an empty file in its place. A connection that is still open keeps the old one, so open it again.
pub fn start_over(path: &Path) -> Result<()> {
    ensure!(holds(path), said!("This is not a practice database"));
    let path = fs::canonicalize(path)?;
    // Windows does not replace a file that is open, and the window still has it open.
    if cfg!(windows) {
        return empty_in_place(&path)
            .with_context(|| said!("Could not empty %{path}", path = path.display()));
    }
    let empty = new_file(&tr!("Starting over"))?;
    // An old journal would bring rows back.
    for companion in companions(&path) {
        fs::remove_file(companion)?;
    }
    fs::rename(&empty, &path).with_context(|| said!("Could not empty %{path}", path = path.display()))
}

/// The way of <https://www.sqlite.org/c3ref/c_dbconfig_defensive.html#sqlitedbconfigresetdatabase>.
fn empty_in_place(path: &Path) -> Result<()> {
    let database = rusqlite::Connection::open(path)?;
    database.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_RESET_DATABASE, true)?;
    Ok(database.execute_batch("VACUUM")?)
}

/// Moves the file to where the person can still get it back.
pub fn move_to_trash(path: &Path) -> Result<()> {
    ensure!(holds(path), said!("This is not a practice database"));
    let path = fs::canonicalize(path)?;
    let files: Vec<PathBuf> = std::iter::once(path.clone()).chain(companions(&path)).collect();
    platform::move_to_trash(&files)
}

fn companions(path: &Path) -> impl Iterator<Item = PathBuf> {
    let path = path.as_os_str().to_owned();
    let names = COMPANIONS.into_iter().map(move |ending| {
        let mut name = path.clone();
        name.push(ending);
        PathBuf::from(name)
    });
    names.filter(|name| name.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_file_can_be_emptied() {
        let path = std::env::temp_dir().join(format!("swale-emptied-{}.db", std::process::id()));
        fill_with_shop(&path).unwrap();
        let open = rusqlite::Connection::open(&path).unwrap();
        let tables =
            || -> i64 { open.query_row("select count(*) from sqlite_schema", [], |row| row.get(0)).unwrap() };
        assert!(tables() > 0);
        empty_in_place(&path).unwrap();
        assert_eq!(tables(), 0);
        drop(open);
        fs::remove_file(path).unwrap();
    }
}
