//! Designs as files of their own, and where the tables of a database were put.

use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use super::layout::Point;
use crate::{
    connections::{data_folder, make_private_folder},
    platform,
};

const EXTENSION: &str = "dbml";

/// Where each table is, by its full name.
pub type Places = BTreeMap<String, Place>;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub x: f32,
    pub y: f32,
}

impl From<Point> for Place {
    fn from(point: Point) -> Self {
        Self { x: point.x, y: point.y }
    }
}

impl From<Place> for Point {
    fn from(place: Place) -> Self {
        Self { x: place.x, y: place.y }
    }
}

/// A design in the designs folder. Its text is plain DBML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedDesign {
    file: PathBuf,
}

/// The one changed last comes first.
pub fn list() -> Result<Vec<SavedDesign>> {
    list_in(&designs_folder()?)
}

/// A new, empty design with a name that is still free.
pub fn create(wanted_name: &str, text: &str) -> Result<SavedDesign> {
    create_in(&designs_folder()?, wanted_name, text)
}

fn designs_folder() -> Result<PathBuf> {
    Ok(data_folder()?.join("designs"))
}

fn list_in(folder: &Path) -> Result<Vec<SavedDesign>> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.with_context(|| format!("Could not read {}", folder.display()))?,
    };
    let mut designs = Vec::new();
    for entry in entries {
        let file = entry?.path();
        if file.extension().is_some_and(|extension| extension == EXTENSION) {
            let changed =
                fs::metadata(&file).and_then(|data| data.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            designs.push((changed, SavedDesign { file }));
        }
    }
    designs.sort_by_key(|(changed, _)| std::cmp::Reverse(*changed));
    Ok(designs.into_iter().map(|(_, design)| design).collect())
}

fn create_in(folder: &Path, wanted_name: &str, text: &str) -> Result<SavedDesign> {
    make_private_folder(folder)?;
    let wanted_name = file_name(wanted_name);
    for number in 1.. {
        let name = if number == 1 { wanted_name.clone() } else { format!("{wanted_name} {number}") };
        let file = folder.join(name).with_added_extension(EXTENSION);
        // Fails instead of replacing a design that is there.
        let created = platform::private_file().write(true).create_new(true).open(&file);
        match created {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            created => {
                let could_not = || format!("Could not write {}", file.display());
                created.and_then(|mut created| created.write_all(text.as_bytes())).with_context(could_not)?;
                return Ok(SavedDesign { file });
            }
        }
    }
    bail!("There is no free name for {wanted_name}")
}

/// Without what a file name cannot hold, or what would lead out of the folder.
fn file_name(name: &str) -> String {
    const FORBIDDEN: &str = if cfg!(windows) { r#"/\:*?"<>|"# } else { "/:" };
    let kept: String = name
        .chars()
        .map(|next| if next.is_control() || FORBIDDEN.contains(next) { ' ' } else { next })
        .collect();
    let kept: String = kept.trim_start_matches([' ', '.']).trim_end().chars().take(80).collect();
    if kept.is_empty() { "Untitled".to_owned() } else { kept }
}

impl SavedDesign {
    pub fn name(&self) -> String {
        self.file.file_stem().unwrap_or_default().to_string_lossy().into_owned()
    }

    pub fn read(&self) -> Result<String> {
        fs::read_to_string(&self.file).with_context(|| format!("Could not read {}", self.file.display()))
    }

    pub fn save(&self, text: &str) -> Result<()> {
        write_and_swap(&self.file, text.as_bytes())
    }

    /// Gives the file another name, and keeps the places of its tables.
    pub fn rename(&mut self, name: &str) -> Result<()> {
        let new_file = self.file.with_file_name(file_name(name)).with_added_extension(EXTENSION);
        if new_file == self.file {
            return Ok(());
        }
        if new_file.exists() {
            bail!("There is already a design called {}", file_name(name));
        }
        let old_places = places_file(&self.places_name())?;
        fs::rename(&self.file, &new_file).with_context(|| format!("Could not rename {}", self.name()))?;
        self.file = new_file;
        // Without them the tables are only placed anew.
        _ = fs::rename(old_places, places_file(&self.places_name())?);
        Ok(())
    }

    /// Into the trash, where it can be taken out again.
    pub fn move_to_trash(&self) -> Result<()> {
        if cfg!(windows) {
            return platform::move_to_trash(std::slice::from_ref(&self.file));
        }
        let home = std::env::home_dir().context("The home folder is unknown")?;
        let trash = home.join(".Trash");
        let named =
            |number: usize| trash.join(format!("{} {number}", self.name())).with_added_extension(EXTENSION);
        let first = trash.join(self.name()).with_added_extension(EXTENSION);
        let mut free = std::iter::once(first).chain((2..).map(named)).filter(|file| !file.exists());
        let target = free.next().context("The trash is full")?;
        fs::rename(&self.file, target).with_context(|| format!("Could not move {} to the trash", self.name()))
    }

    /// Names its places next to those of databases.
    pub fn places_name(&self) -> String {
        format!("design/{}", self.name())
    }
}

/// Empty when nothing was moved yet, or when the file is damaged: then the tables are placed anew.
pub fn load_places(name: &str) -> Places {
    let content = places_file(name).ok().and_then(|file| fs::read(file).ok());
    content.and_then(|content| serde_json::from_slice(&content).ok()).unwrap_or_default()
}

pub fn save_places(name: &str, places: &Places) -> Result<()> {
    write_and_swap(&places_file(name)?, &serde_json::to_vec(places)?)
}

fn places_file(name: &str) -> Result<PathBuf> {
    // Every other byte becomes a number, so two names never share a file and none leads elsewhere.
    let mut safe = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() {
            safe.push(char::from(byte));
        } else {
            safe.push_str(&format!("_{byte:02x}"));
        }
    }
    // File names end at 255 bytes.
    safe.truncate(200);
    Ok(data_folder()?.join("diagrams").join(safe).with_added_extension("json"))
}

/// A crash halfway keeps what was there.
fn write_and_swap(file: &Path, content: &[u8]) -> Result<()> {
    let could_not = || format!("Could not write {}", file.display());
    make_private_folder(file.parent().with_context(could_not)?)?;
    let new_file = file.with_added_extension("new");
    let opened = platform::private_file().write(true).create(true).truncate(true).open(&new_file);
    opened.and_then(|mut opened| opened.write_all(content)).with_context(could_not)?;
    fs::rename(&new_file, file).with_context(could_not)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_design_never_replaces_another_or_leaves_its_folder() {
        let folder = std::env::temp_dir().join(format!("swale-designs-{}", std::process::id()));
        assert_eq!(list_in(&folder).unwrap(), []);
        let first = create_in(&folder, "../Shop: v1.2", "Table a {\n}").unwrap();
        let second = create_in(&folder, "../Shop: v1.2", "").unwrap();
        assert_eq!((first.name(), second.name()), ("Shop  v1.2".into(), "Shop  v1.2 2".into()));
        assert_eq!(first.file.parent(), Some(folder.as_path()));
        assert_eq!(first.read().unwrap(), "Table a {\n}");
        first.save("Table b {\n}").unwrap();
        assert_eq!(first.read().unwrap(), "Table b {\n}");
        assert_eq!(list_in(&folder).unwrap().len(), 2);
        fs::remove_dir_all(folder).unwrap();
    }
}
