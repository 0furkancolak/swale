//! Windows has no terminal that a program without a window can be given the way `prompted.rs` does it.
//!
//! shortcut: no backup, restore or undo through the engine's own tools on Windows, upgrade with a pseudo console.

use std::{
    ffi::OsStr,
    io::{Read, Write},
};

use anyhow::{Result, bail};

use super::tools::NOT_ON_WINDOWS;

pub enum Pipe<'a> {
    None,
    Output(&'a mut (dyn Write + Send)),
    Input(&'a mut (dyn Read + Send)),
}

pub fn run(_: &OsStr, _: &[String], _: Option<&str>, _: Pipe<'_>, _: impl FnMut() -> bool) -> Result<()> {
    bail!(said!(NOT_ON_WINDOWS))
}
