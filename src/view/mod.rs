//! The window: a page of connections, and one open database at a time.

mod activity;
pub mod admin;
pub mod approval;
mod ask_bar;
mod backup;
mod browser;
mod cell_block;
mod changes;
pub mod changes_page;
mod claude_reach;
mod clients;
mod column_filters;
mod completion;
mod connect_form;
mod connection_switch;
mod connections_menu;
mod connections_page;
mod copying;
mod databases;
mod date_chooser;
pub mod diagram;
mod documents;
mod editing;
mod export_button;
mod filter_field;
mod find_rows;
mod format;
mod frame;
mod grid;
mod grid_menu;
mod health;
#[cfg(target_os = "macos")]
mod icloud;
mod key_tree;
mod key_value;
mod keys;
mod local_databases;
pub mod menus;
mod outline;
mod overview;
mod pages;
mod palette;
mod parts;
mod practice;
mod requests;
mod row_form;
mod rows;
pub mod settings;
mod shape;
mod sidebar;
mod similar;
mod slow_queries;
mod sql_colors;
mod structure;
mod table_view;
mod terminal;
pub mod transfer;
mod update_bar;
mod value_editor;
pub mod workbench;
mod workspace;

pub use activity::ActivityView;
pub use approval::Confirmed;
pub use backup::{ImportForm, TakenOver, choose_import, open_export, open_import};
pub use clients::{AccessChanged, ClientsView};
#[cfg(target_os = "macos")]
pub use icloud::{ICloudChanged, ICloudView, Importing, open_icloud};
pub use workspace::Workspace;

/// Registers the keys that only Swale uses.
pub fn init(cx: &mut gpui_kit::App) {
    cx.default_global::<crate::settings::Settings>();
    grid::init(cx);
    terminal::init(cx);
    table_view::init(cx);
    outline::init(cx);
    find_rows::init(cx);
    date_chooser::init(cx);
    keys::init(cx);
    workbench::init(cx);
    menus::init(cx);
}

/// How tall the rows of every grid are.
fn grid_size(cx: &gpui_kit::App) -> gpui_kit::component::Size {
    use crate::settings::{Density, Settings};
    use gpui_kit::component::Size;
    match cx.global::<Settings>().density {
        Density::Compact => Size::XSmall,
        Density::Regular => Size::Small,
        Density::Roomy => Size::Large,
    }
}
