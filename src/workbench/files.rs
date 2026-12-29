//! Files that only this user can read. Queries can hold personal data.

use std::{
    fs,
    io::{ErrorKind, Write as _},
    path::Path,
};

use anyhow::{Context as _, Result};

use crate::{connections::make_private_folder, platform};

/// None when there is no such file.
pub fn read(file: &Path) -> Result<Option<String>> {
    match fs::read_to_string(file) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        content => Ok(Some(content.with_context(|| said!("Could not read %{file}", file = file.display()))?)),
    }
}

/// Writes a new file and then swaps it in, so a crash halfway keeps the old one.
pub fn write(file: &Path, content: &str) -> Result<()> {
    let could_not_write = || tr!("Could not write %{file}", file = file.display());
    make_folder_of(file)?;
    let mut new_name = file.file_name().unwrap_or_default().to_owned();
    new_name.push(".new");
    let new_file = file.with_file_name(new_name);
    // One left from a crash may have other permissions.
    remove(&new_file)?;
    let mut writer = platform::private_file()
        .write(true)
        .create_new(true)
        .open(&new_file)
        .with_context(could_not_write)?;
    writer.write_all(content.as_bytes()).with_context(could_not_write)?;
    fs::rename(&new_file, file).with_context(could_not_write)
}

pub fn append(file: &Path, content: &str) -> Result<()> {
    let could_not_write = || tr!("Could not write %{file}", file = file.display());
    make_folder_of(file)?;
    let mut writer =
        platform::private_file().append(true).create(true).open(file).with_context(could_not_write)?;
    writer.write_all(content.as_bytes()).with_context(could_not_write)
}

pub fn rename(from: &Path, to: &Path) -> Result<()> {
    make_folder_of(to)?;
    fs::rename(from, to).with_context(|| said!("Could not rename %{from}", from = from.display()))
}

/// Fine when there is no such file.
pub fn remove(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| said!("Could not delete %{file}", file = file.display()))
        }
        _ => Ok(()),
    }
}

fn make_folder_of(file: &Path) -> Result<()> {
    file.parent().map_or(Ok(()), make_private_folder)
}
