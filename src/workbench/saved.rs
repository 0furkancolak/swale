//! Saved queries: plain `.sql` files in folders, so any other program can use them too.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};

use super::files;

const EXTENSION: &str = "sql";
/// Deeper folders are not listed, so a link that points at its own folder ends.
const MAX_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedQuery {
    /// With its folders, such as `Reports/Monthly sales`.
    pub name: String,
}

#[derive(Clone)]
pub struct SavedQueries {
    folder: PathBuf,
}

impl SavedQueries {
    pub fn in_data_folder(data_folder: &Path) -> Self {
        Self { folder: data_folder.join("queries") }
    }

    /// By name, and what is in a folder together.
    pub fn list(&self) -> Result<Vec<SavedQuery>> {
        let mut queries = Vec::new();
        list_folder(&self.folder, "", 0, &mut queries)?;
        queries.sort_by_key(|query| query.name.to_lowercase());
        Ok(queries)
    }

    pub fn read(&self, name: &str) -> Result<String> {
        files::read(&self.file_of(name)?)?.with_context(|| said!("%{name} no longer exists", name))
    }

    pub fn exists(&self, name: &str) -> Result<bool> {
        Ok(self.file_of(name)?.exists())
    }

    /// Replaces the one with the same name.
    pub fn save(&self, name: &str, text: &str) -> Result<()> {
        files::write(&self.file_of(name)?, text)
    }

    /// Fails when there is one with the new name.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (old, new) = (self.file_of(from)?, self.file_of(to)?);
        // On a Mac `Sales` and `sales` are the same file, and may still be renamed.
        if from.to_lowercase() != to.to_lowercase() && new.exists() {
            bail!(said!("There is already a query with this name"));
        }
        files::rename(&old, &new)
    }

    /// The name itself, or with the first number that is free.
    pub fn free_name(&self, name: &str) -> Result<String> {
        let mut free = name.to_owned();
        let mut number = 2;
        while self.exists(&free)? {
            free = format!("{name} {number}");
            number += 1;
        }
        Ok(free)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        files::remove(&self.file_of(name)?)
    }

    /// A name cannot lead out of the folder, and cannot make a hidden file.
    fn file_of(&self, name: &str) -> Result<PathBuf> {
        let parts: Vec<&str> = name.split('/').map(str::trim).collect();
        if parts.iter().any(|part| part.is_empty()) {
            bail!(said!("Every part of the name needs a letter or a number"));
        }
        if parts.iter().any(|part| part.starts_with('.') || part.contains(['\0', ':', '\\'])) {
            bail!(said!("A name cannot start with a dot or contain a colon or a backslash"));
        }
        if parts.len() > MAX_DEPTH {
            bail!(said!("Folders can be %{levels} deep", levels = MAX_DEPTH - 1));
        }
        Ok(self.folder.join(format!("{}.{EXTENSION}", parts.join("/"))))
    }
}

fn list_folder(folder: &Path, prefix: &str, depth: usize, queries: &mut Vec<SavedQuery>) -> Result<()> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries.with_context(|| said!("Could not read %{folder}", folder = folder.display()))?,
    };
    for entry in entries {
        let path = entry?.path();
        let is_folder = path.is_dir();
        let name = if is_folder { path.file_name() } else { path.file_stem() };
        let Some(name) = name.and_then(|name| name.to_str()).filter(|name| !name.starts_with('.')) else {
            continue;
        };
        if is_folder && depth + 1 < MAX_DEPTH {
            list_folder(&path, &format!("{prefix}{name}/"), depth + 1, queries)?;
        } else if !is_folder && path.extension().is_some_and(|extension| extension == EXTENSION) {
            queries.push(SavedQuery { name: format!("{prefix}{name}") });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    #[test]
    fn queries_are_plain_files_and_stay_in_their_folder() {
        let data_folder = env::temp_dir().join(format!("swale-saved-{}", std::process::id()));
        let saved = SavedQueries::in_data_folder(&data_folder);
        assert_eq!(saved.list().unwrap(), []);
        saved.save("Reports/Monthly sales v1.2", "select 1").unwrap();
        saved.save("all", "select 2").unwrap();
        saved.save("all", "select 3").unwrap();
        fs::write(data_folder.join("queries/notes.txt"), "not a query").unwrap();

        let names: Vec<String> = saved.list().unwrap().into_iter().map(|query| query.name).collect();
        assert_eq!(names, ["all", "Reports/Monthly sales v1.2"]);
        let file = data_folder.join("queries/Reports/Monthly sales v1.2.sql");
        assert_eq!(fs::read_to_string(file).unwrap(), "select 1");
        assert_eq!(saved.read("all").unwrap(), "select 3");
        for bad_name in ["", "a//b", "../x", "/etc/x", ".x", "a/b/c/d/e"] {
            assert!(saved.save(bad_name, "").is_err(), "{bad_name}");
        }
        assert_eq!(saved.free_name("new").unwrap(), "new");
        assert_eq!(saved.free_name("all").unwrap(), "all 2");
        assert!(saved.rename("all", "Reports/Monthly sales v1.2").is_err());
        assert!(saved.rename("all", "../all").is_err());
        saved.rename("all", "Old/All").unwrap();
        assert_eq!(saved.read("Old/All").unwrap(), "select 3");
        saved.rename("Old/All", "all").unwrap();
        saved.delete("all").unwrap();
        assert!(!saved.exists("all").unwrap());
        fs::remove_dir_all(data_folder).unwrap();
    }
}
