rust_i18n::i18n!("locales");

// First, because its macros are used everywhere below.
#[macro_use]
pub mod language;

pub mod activity;
pub mod admin;
pub mod assets;
pub mod assistant;
pub mod backup;
pub mod certificates;
pub mod clipboard;
// iCloud Keychain is on Apple's systems only.
#[cfg(target_os = "macos")]
pub mod cloud;
pub mod connection_url;
pub mod connections;
pub mod db;
pub mod diagram;
pub mod discovery;
pub mod export;
pub mod filter;
pub mod find;
pub mod guard;
pub mod health;
pub mod mcp;
pub mod picture;
pub mod platform;
pub mod practice;
pub mod products;
pub mod runtime;
pub mod schema;
pub mod secrets;
pub mod session_settings;
pub mod settings;
pub mod slow;
pub mod ssh;
pub mod suggest;
pub mod terminal;
pub mod theme;
pub mod transfer;
pub mod tunnel;
pub mod undo;
mod update;
pub mod view;
pub mod workbench;
