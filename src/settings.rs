//! The few things a person can change, in one JSON file.

use std::{
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui_kit::{App, Global};
use serde::{Deserialize, Serialize};

use crate::{connections::data_folder, workbench::files};

const FILE: &str = "settings.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Density {
    Compact,
    Regular,
    Roomy,
}

impl Density {
    pub const ALL: [Self; 3] = [Self::Compact, Self::Regular, Self::Roomy];

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => phrase!("Compact"),
            Self::Regular => phrase!("Regular"),
            Self::Roomy => phrase!("Roomy"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    Dark,
    Light,
    System,
}

impl Appearance {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dark => phrase!("Dark"),
            Self::Light => phrase!("Light"),
            Self::System => phrase!("Same as the system"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// None is the one of the system.
    pub language: Option<String>,
    pub appearance: Appearance,
    pub font_size: u16,
    pub density: Density,
    pub page_rows: usize,
    /// Zero waits for ever.
    pub time_limit_seconds: u64,
    pub keeps_history: bool,
    pub continues_last_session: bool,
    /// Names and words while a query is typed.
    pub suggests: bool,
    pub wraps_lines: bool,
    /// The list of query files beside a query.
    pub shows_query_files: bool,
    /// In spaces.
    pub tab_width: usize,
    /// How much the records may take that undo changes.
    pub undo_gigabytes: u64,
}

impl Settings {
    pub const FONT_SIZES: [u16; 5] = [12, 13, 14, 15, 16];
    pub const PAGE_ROWS: [usize; 4] = [100, 200, 500, 1_000];
    pub const UNDO_GIGABYTES: [u64; 5] = [1, 2, 5, 20, 100];
    pub const TIME_LIMITS: [u64; 5] = [10, 30, 120, 600, 0];
    pub const TAB_WIDTHS: [usize; 3] = [2, 4, 8];
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: None,
            // As Swale was before there was a choice.
            appearance: Appearance::Dark,
            font_size: 14,
            density: Density::Regular,
            page_rows: 200,
            time_limit_seconds: 30,
            keeps_history: true,
            continues_last_session: true,
            suggests: true,
            wraps_lines: true,
            shows_query_files: true,
            tab_width: 2,
            undo_gigabytes: 2,
        }
    }
}

impl Global for Settings {}

// The drivers read these, and they do not know the window.
static PAGE_ROWS: AtomicUsize = AtomicUsize::new(200);
static TIME_LIMIT_SECONDS: AtomicU64 = AtomicU64::new(30);
static UNDO_GIGABYTES: AtomicU64 = AtomicU64::new(2);

pub fn page_rows() -> usize {
    PAGE_ROWS.load(Ordering::Relaxed)
}

pub fn undo_gigabytes() -> u64 {
    UNDO_GIGABYTES.load(Ordering::Relaxed)
}

/// Zero waits for ever, which is what most servers mean by it too.
pub fn time_limit_seconds() -> u64 {
    TIME_LIMIT_SECONDS.load(Ordering::Relaxed)
}

pub fn time_limit() -> Duration {
    match time_limit_seconds() {
        0 => Duration::MAX,
        seconds => Duration::from_secs(seconds),
    }
}

/// A file that cannot be read gives the defaults, and stays as it is until something is changed.
pub fn load() -> Settings {
    let read = || -> Result<Settings> {
        let content = files::read(&data_folder()?.join(FILE))?;
        content.map_or_else(|| Ok(Settings::default()), |content| understand(&content))
    };
    read().unwrap_or_default()
}

pub fn apply(settings: Settings, cx: &mut App) {
    PAGE_ROWS.store(settings.page_rows, Ordering::Relaxed);
    TIME_LIMIT_SECONDS.store(settings.time_limit_seconds, Ordering::Relaxed);
    UNDO_GIGABYTES.store(settings.undo_gigabytes, Ordering::Relaxed);
    crate::theme::show(settings.appearance, settings.font_size, cx);
    crate::language::choose(settings.language.as_deref());
    crate::view::menus::show(cx);
    cx.set_global(settings);
    cx.refresh_windows();
}

pub fn save(settings: &Settings) -> Result<()> {
    files::write(&data_folder()?.join(FILE), &serde_json::to_string_pretty(settings)?)
}

/// A number that is not offered was typed by hand. It is kept within what the app can stand.
fn understand(content: &str) -> Result<Settings> {
    let mut settings: Settings =
        serde_json::from_str(content).context(said!("The settings could not be read"))?;
    settings.font_size = settings.font_size.clamp(10, 24);
    settings.page_rows = settings.page_rows.clamp(10, 1_000);
    settings.tab_width = settings.tab_width.clamp(1, 8);
    settings.undo_gigabytes = settings.undo_gigabytes.clamp(1, 1_000);
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_and_wild_values_become_usable_ones() {
        let settings = understand(
            r#"{"page_rows": 9000000, "font_size": 1, "tab_width": 0, "undo_gigabytes": 99999999999999, "unknown": 1}"#,
        )
        .unwrap();
        assert_eq!((settings.page_rows, settings.font_size), (1_000, 10));
        assert_eq!((settings.tab_width, settings.undo_gigabytes), (1, 1_000));
        assert!(settings.keeps_history);
        assert!(understand("{ half").is_err());
    }
}
