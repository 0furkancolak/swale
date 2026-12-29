//! The menu beside "Add connection": what is about all connections together.

use gpui_kit::{
    assets::IconName,
    component::{
        WindowExt as _,
        button::Button,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    *,
};

#[cfg(target_os = "macos")]
use super::icloud::{ICloudChanged, Importing, open_icloud};
use super::{
    backup::{ImportForm, TakenOver, choose_import, open_export},
    clients::{AccessChanged, ClientsView},
    connections_page::ConnectionsPage,
};
#[cfg(target_os = "macos")]
use crate::{cloud, runtime};
use crate::{connections::Connection, workbench::import::Tool};
#[cfg(target_os = "macos")]
use gpui_kit::component::notification::Notification;

pub fn connections_menu(page: WeakEntity<ConnectionsPage>) -> impl IntoElement {
    let button = Button::new("connections-menu").outline().icon(IconName::Ellipsis).tooltip(
        if cfg!(target_os = "macos") {
            tr!("Import, backup, iCloud and AI clients")
        } else {
            tr!("Import, backup and AI clients")
        },
    );
    button.dropdown_menu(move |menu, _, cx| {
        let has_connections = !connections_of(&page, cx).is_empty();
        let item =
            |label: String, run: fn(WeakEntity<ConnectionsPage>, Vec<Connection>, &mut Window, &mut App)| {
                let page = page.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    run(page.clone(), connections_of(&page, cx), window, cx);
                })
            };
        let export = item(tr!("Export connections…"), |_, connections, window, cx| {
            open_export(connections, window, cx);
        });
        let menu = Tool::ALL.iter().copied().fold(menu, |menu, tool| {
            let page = page.clone();
            let from_tool = PopupMenuItem::new(tr!("Import from %{tool}…", tool = tool.label()));
            menu.item(from_tool.on_click(move |_, window, cx| {
                _ = page.update(cx, |page, cx| page.import(tool, window, cx));
            }))
        });
        let menu = menu
            .item(item(tr!("Import a Swale backup…"), import))
            .item(export.disabled(!has_connections))
            .separator();
        #[cfg(target_os = "macos")]
        let menu = menu.item(item(tr!("iCloud Keychain…"), show_icloud));
        menu.item(item(tr!("AI clients…"), show_clients))
    })
}

/// Call it after the person changed the details of a connection. Its copy in iCloud Keychain, if it has one, gets
/// them too.
#[cfg(target_os = "macos")]
pub fn update_icloud_copy(connection: &Connection, window: &mut Window, cx: &mut App) {
    if !connection.is_in_icloud {
        return;
    }
    let connection = connection.clone();
    let copied = runtime::spawn_blocking(cx, move || cloud::copy_connection(&connection));
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = copied.await {
                let text = tr!(
                    "The copy in iCloud Keychain is still the old one: %{error}",
                    error = format!("{error:#}")
                );
                _ = cx.update(|window, cx| window.push_notification(Notification::error(text), cx));
            }
        })
        .detach();
}

fn connections_of(page: &WeakEntity<ConnectionsPage>, cx: &App) -> Vec<Connection> {
    page.read_with(cx, |page, _| page.connections().to_vec()).unwrap_or_default()
}

fn import(
    page: WeakEntity<ConnectionsPage>,
    connections: Vec<Connection>,
    window: &mut Window,
    cx: &mut App,
) {
    choose_import(connections, window, cx, move |form, window, cx| {
        keep_taken_over(page, &form, window, cx);
    });
}

fn keep_taken_over(
    page: WeakEntity<ConnectionsPage>,
    form: &Entity<ImportForm>,
    window: &mut Window,
    cx: &mut App,
) {
    let taken = window.subscribe(form, cx, move |_, TakenOver(connections), _, cx| {
        _ = page.update(cx, |page, cx| page.take_over(connections, cx));
    });
    taken.detach();
}

#[cfg(target_os = "macos")]
fn show_icloud(
    page: WeakEntity<ConnectionsPage>,
    connections: Vec<Connection>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = open_icloud(connections, window, cx);
    let importing = window.subscribe(&view, cx, {
        let page = page.clone();
        move |_, Importing(form), window, cx| keep_taken_over(page.clone(), form, window, cx)
    });
    let changed = window.subscribe(&view, cx, move |_, changed: &ICloudChanged, _, cx| {
        _ = page.update(cx, |page, cx| {
            page.change_one(
                &changed.connection_id,
                |connection| {
                    connection.is_in_icloud = changed.is_in_icloud;
                },
                cx,
            )
        });
    });
    importing.detach();
    changed.detach();
}

fn show_clients(
    page: WeakEntity<ConnectionsPage>,
    connections: Vec<Connection>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| ClientsView::new(connections, cx));
    let changed = window.subscribe(&view, cx, move |_, changed: &AccessChanged, _, cx| {
        _ = page.update(cx, |page, cx| {
            page.change_one(
                &changed.connection_id,
                |connection| {
                    connection.client_access = changed.access;
                },
                cx,
            )
        });
    });
    changed.detach();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.w(px(860.)).child(div().h(px(560.)).child(view.clone())).on_ok(|_, _, _| false)
    });
}
