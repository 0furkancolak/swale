//! The page of saved connections: search, favourites, groups, their order, and bringing them from other tools.

use std::path::PathBuf;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        label::Label,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    connections_menu::connections_menu,
    keys::NewConnection,
    local_databases::LocalDatabases,
    parts::{color_dot, logo_of, render_logo},
    workbench::dialog_button,
    workspace::environment_tag,
};
use crate::{
    connection_url::{self, ConnectionUrl},
    connections::{Connection, ConnectionColor},
    platform::THIS_COMPUTER,
    products::PRODUCTS,
    runtime,
    workbench::{
        arrange::{groups, move_to, neighbour, sections},
        import::{Found, Tool},
    },
};

pub enum PageEvent {
    Add,
    AddPractice,
    Open(Connection),
    Edit(Connection),
    Remove(Connection),
    /// Order, groups, favourites or new ones from another tool. The list has to be saved.
    Changed(Vec<Connection>),
}

pub struct ConnectionsPage {
    connections: Vec<Connection>,
    /// What runs on this Mac.
    local_databases: Option<Entity<LocalDatabases>>,
    search: Entity<InputState>,
    _searched: Subscription,
}

impl EventEmitter<PageEvent> for ConnectionsPage {}

/// What is dragged: the id and the name of a connection.
#[derive(Clone)]
struct Dragged {
    id: String,
    name: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_3()
            .py_1p5()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.foreground)
            .child(self.name.clone())
    }
}

impl ConnectionsPage {
    pub fn new(connections: Vec<Connection>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Find a connection")));
        let searched = cx.subscribe(&search, |page: &mut Self, search, event, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                let text = search.read(cx).value();
                let first = sections(&page.connections, &text).first().map(|section| section.places[0]);
                if let Some(place) = first.filter(|_| !text.trim().is_empty()) {
                    cx.emit(PageEvent::Open(page.connections[place].clone()));
                }
            }
            _ => {}
        });
        Self { connections, local_databases: None, search, _searched: searched }
    }

    pub fn connections(&self) -> &[Connection] {
        &self.connections
    }

    /// From a backup or iCloud Keychain. One with the same id takes the place of the saved one.
    pub fn take_over(&mut self, taken: &[Connection], cx: &mut Context<Self>) {
        self.change(
            |list| {
                for connection in taken {
                    match list.iter_mut().find(|saved| saved.id == connection.id) {
                        Some(saved) => saved.clone_from(connection),
                        None => list.push(connection.clone()),
                    }
                }
            },
            cx,
        );
    }

    pub fn set_connections(&mut self, connections: Vec<Connection>, cx: &mut Context<Self>) {
        self.connections = connections;
        cx.notify();
    }

    pub fn set_local_databases(&mut self, list: Option<Entity<LocalDatabases>>, cx: &mut Context<Self>) {
        self.local_databases = list;
        cx.notify();
    }

    fn change(&mut self, change: impl FnOnce(&mut Vec<Connection>), cx: &mut Context<Self>) {
        change(&mut self.connections);
        cx.emit(PageEvent::Changed(self.connections.clone()));
        cx.notify();
    }

    pub fn change_one(&mut self, id: &str, change: impl FnOnce(&mut Connection), cx: &mut Context<Self>) {
        self.change(
            |connections| {
                if let Some(connection) = connections.iter_mut().find(|connection| connection.id == id) {
                    change(connection);
                }
            },
            cx,
        );
    }

    fn ask_for_group(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Name")));
        let page = cx.entity().downgrade();
        let needs_focus = std::cell::Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if needs_focus.replace(false) {
                name.focus_handle(cx).focus(window, cx);
            }
            let (page, typed, id) = (page.clone(), name.clone(), id.clone());
            dialog
                .title(tr!("New group"))
                .w(px(360.))
                .child(Input::new(&name).id("group-name").aria_label(tr!("Name")))
                .footer(dialog_button("create-group", tr!("Create")))
                .on_ok(move |_, _, cx| {
                    let group = typed.read(cx).value().trim().to_owned();
                    if group.is_empty() {
                        return false;
                    }
                    _ = page.update(cx, |page, cx| {
                        page.change_one(&id, |connection| connection.group = group, cx);
                    });
                    true
                })
        });
    }

    // Importing

    /// Reads the files of the tool only now, after the person chose it.
    pub fn import(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let read = runtime::spawn_blocking(cx, move || {
            let home = std::env::home_dir().unwrap_or_default();
            let files: Vec<PathBuf> = tool.files(&home);
            if files.is_empty() {
                anyhow::bail!(said!(
                    "No connections of %{tool} were found on %{computer}",
                    tool = tool.label(),
                    computer = tr!(THIS_COMPUTER)
                ));
            }
            let mut found = Vec::new();
            for file in files {
                found.extend(tool.read(&file)?);
            }
            Ok(found)
        });
        cx.spawn_in(window, async move |page, cx| {
            let found = read.await;
            _ = page.update_in(cx, |page, window, cx| match found {
                Ok(found) => page.choose_imported(tool, found, window, cx),
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
    }

    fn choose_imported(
        &mut self,
        tool: Tool,
        found: Vec<Found>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known: Vec<&str> = self.connections.iter().map(|connection| connection.url.as_str()).collect();
        let unusable = found.iter().filter(|found| as_connection(found).is_none());
        let left_out: Vec<String> = unusable.map(|found| found.name.clone()).collect();
        let new = found.iter().filter_map(as_connection);
        let new: Vec<(Connection, bool)> = new
            .filter(|connection| !known.contains(&connection.url.as_str()))
            .map(|new| (new, true))
            .collect();
        if new.is_empty() {
            let text = tr!("%{tool} has no connection that Swale can add.", tool = tool.label());
            return window.push_notification(Notification::info(text), cx);
        }
        let choices = cx.new(|_| Choices { found: new, left_out });
        let page = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (page, choices) = (page.clone(), choices.clone());
            dialog
                .title(tr!("Import from %{tool}", tool = tool.label()))
                .w(px(520.))
                .child(choices.clone())
                .footer(dialog_button("import-chosen", tr!("Import")))
                .on_ok(move |_, _, cx| {
                    let chosen = choices.read(cx).found.iter().filter(|(_, is_chosen)| *is_chosen);
                    let chosen: Vec<Connection> = chosen.map(|(connection, _)| connection.clone()).collect();
                    _ = page.update(cx, |page, cx| page.change(|list| list.extend(chosen), cx));
                    true
                })
        });
    }

    // Rendering

    fn fill_menu(
        menu: PopupMenu,
        connection: &Connection,
        connections: &[Connection],
        page: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let item = |label: String, act: Box<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)>| {
            let page = page.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                _ = page.update(cx, |page, cx| act(page, window, cx));
            })
        };
        let id = connection.id.clone();
        let step = |label: String, steps: isize| {
            let id = id.clone();
            let target = neighbour(connections, &id, steps);
            item(
                label,
                Box::new(move |page, _, cx| {
                    if let Some(target) = &target {
                        page.change(|connections| move_to(connections, &id, target), cx);
                    }
                }),
            )
            .disabled(neighbour(connections, &connection.id, steps).is_none())
        };
        let to_group = |label: String, group: String| {
            let id = id.clone();
            let is_current = connection.group == group;
            item(
                label,
                Box::new(move |page, _, cx| {
                    page.change_one(&id, |connection| connection.group = group.clone(), cx);
                }),
            )
            .checked(is_current)
        };
        let (edited, removed) = (connection.clone(), connection.clone());
        let mut menu = menu
            .item(item(tr!("Edit…"), Box::new(move |_, _, cx| cx.emit(PageEvent::Edit(edited.clone())))))
            .item(step(tr!("Move up"), -1))
            .item(step(tr!("Move down"), 1))
            .submenu(tr!("Color"), window, cx, {
                let (page, id, current) = (page.clone(), id.clone(), connection.color);
                move |menu, _, _| Self::fill_color_menu(menu, &id, current, &page)
            })
            .separator()
            .label(tr!("Group"))
            .item(to_group(tr!("None"), String::new()));
        for group in groups(connections) {
            menu = menu.item(to_group(group.clone(), group));
        }
        let new_group_id = id.clone();
        menu.item(item(
            tr!("New group…"),
            Box::new(move |page, window, cx| page.ask_for_group(new_group_id.clone(), window, cx)),
        ))
        .separator()
        .item(item(tr!("Remove…"), Box::new(move |_, _, cx| cx.emit(PageEvent::Remove(removed.clone())))))
    }

    fn fill_color_menu(
        menu: PopupMenu,
        id: &str,
        current: Option<ConnectionColor>,
        page: &WeakEntity<Self>,
    ) -> PopupMenu {
        let choose = |item: PopupMenuItem, color: Option<ConnectionColor>| {
            let (page, id) = (page.clone(), id.to_owned());
            item.checked(current == color).on_click(move |_, _, cx| {
                _ = page.update(cx, |page, cx| {
                    page.change_one(&id, |connection| connection.color = color, cx);
                });
            })
        };
        let none = choose(PopupMenuItem::new(tr!("None")), None);
        ConnectionColor::ALL.into_iter().fold(menu.item(none), |menu, color| {
            let name = format!("{color:?}");
            let shown = name.clone();
            let item = PopupMenuItem::element(move |_, _| {
                h_flex().gap_2().child(color_dot(color)).child(shown.clone())
            });
            menu.item(choose(item.accessibility_label(name), Some(color)))
        })
    }

    fn render_connection(&self, place: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let connection = &self.connections[place];
        let url = connection_url::parse(&connection.url).map(|pasted| pasted.url);
        let product = url.as_ref().map_or_else(|| tr!("Unknown"), |url| url.product.label().to_owned());
        let summary = url.map(|url| url.summary()).unwrap_or_default();
        let id = connection.id.clone();
        let is_favourite = connection.is_favourite;
        let favourite = Button::new(("favourite", place))
            .ghost()
            .small()
            .icon(Icon::new(IconName::Star).text_color(if is_favourite {
                theme.foreground
            } else {
                theme.muted_foreground.opacity(0.5)
            }))
            .tooltip(if is_favourite { tr!("Remove from favourites") } else { tr!("Add to favourites") })
            .on_click(cx.listener({
                let id = id.clone();
                move |page, _, _, cx| {
                    cx.stop_propagation();
                    page.change_one(&id, |connection| connection.is_favourite = !is_favourite, cx);
                }
            }));
        let page = cx.entity().downgrade();
        let (menu_connection, all) = (connection.clone(), self.connections.clone());
        let more = Button::new(("connection-more", place))
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .tooltip(tr!("More"))
            .dropdown_menu(move |menu, window, cx| {
                Self::fill_menu(menu, &menu_connection, &all, &page, window, cx)
            });
        let opened = connection.clone();
        let logo = render_logo(&logo_of(&connection.url), cx).size_5();
        let texts = v_flex()
            .flex_1()
            .min_w_0()
            .items_start()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_sm().font_medium().child(connection.name.clone()))
                    .children(connection.color.map(color_dot)),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(format!("{product}, {summary}")));
        let open = Button::new(("open", place))
            .ghost()
            .w_full()
            .h(px(56.))
            .px_6()
            .accessibility_label(tr!("Open %{connection}", connection = connection.name))
            // Leaves room for the buttons drawn over this one.
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_4()
                    .child(logo)
                    .child(texts)
                    .children(environment_tag(connection, cx))
                    .child(div().w(px(72.))),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PageEvent::Open(opened.clone()))));
        let dragged = Dragged { id: id.clone(), name: connection.name.clone().into() };
        let drop_color = theme.accent;
        div()
            .id(("connection", place))
            .relative()
            .border_t_1()
            .border_color(theme.border)
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<Dragged>(move |style, _, _, _| style.bg(drop_color))
            .on_drop(cx.listener(move |page, dragged: &Dragged, _, cx| {
                if dragged.id != id {
                    page.change(|connections| move_to(connections, &dragged.id, &id), cx);
                }
            }))
            .child(open)
            .child(h_flex().absolute().right_6().top_0().h_full().gap_1().child(favourite).child(more))
    }
}

impl Render for ConnectionsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let is_empty = self.connections.is_empty();
        let search = self.search.read(cx).value();
        let sections = sections(&self.connections, &search);
        let nothing_found = (sections.is_empty() && !is_empty).then(|| {
            div()
                .px_6()
                .py_4()
                .border_t_1()
                .border_color(border)
                .text_sm()
                .text_color(muted)
                .child(tr!("Nothing found"))
        });
        let rows: Vec<_> = sections
            .into_iter()
            .map(|section| {
                let title = (!section.title.is_empty()).then(|| {
                    div()
                        .px_6()
                        .pt_4()
                        .pb_2()
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(section.title.clone())
                });
                let rows: Vec<_> =
                    section.places.into_iter().map(|place| self.render_connection(place, cx)).collect();
                v_flex().children(title).children(rows)
            })
            .collect();
        let title = if is_empty { tr!("Add your first database") } else { tr!("Connections") };
        let engines = is_empty.then(|| {
            div()
                .text_sm()
                .text_color(muted)
                .child(tr!("PostgreSQL, MySQL, SQLite, MongoDB, Redis and more."))
        });
        let add = Button::new("add-connection")
            .primary()
            .label(tr!("Add connection"))
            .tooltip_with_action(tr!("Add connection"), &NewConnection, None)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PageEvent::Add)));
        let practice = Button::new("new-practice")
            .outline()
            .label(tr!("New practice database"))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(PageEvent::AddPractice)));
        let heading = h_flex()
            .justify_between()
            .gap_6()
            .child(v_flex().min_w_0().gap_1().child(div().text_xl().child(title)).children(engines))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_2()
                    .child(connections_menu(cx.entity().downgrade()))
                    .child(practice)
                    .child(add),
            );
        let search = (!is_empty).then(|| {
            Input::new(&self.search)
                .id("find-connection")
                .aria_label(tr!("Find a connection"))
                .cleanable(true)
                .prefix(Icon::new(IconName::Search).small().text_color(muted))
        });
        let column = v_flex()
            .w_full()
            .max_w(px(720.))
            .min_h_full()
            .mx_auto()
            .border_x_1()
            .border_color(border)
            .child(v_flex().px_6().py_8().gap_6().child(heading).children(search))
            .children(rows)
            .children(nothing_found)
            .when(!is_empty, |this| this.child(div().border_t_1().border_color(border)))
            .children(self.local_databases.clone().map(|list| div().px_6().py_6().child(list)));
        div().size_full().px_6().overflow_y_scrollbar().child(column)
    }
}

/// The connections of another tool, each with a box to leave it out.
struct Choices {
    found: Vec<(Connection, bool)>,
    /// Names of what Swale cannot use.
    left_out: Vec<String>,
}

impl Render for Choices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let rows: Vec<_> = self
            .found
            .iter()
            .enumerate()
            .map(|(index, (connection, is_chosen))| {
                let summary = connection_url::parse(&connection.url).map(|pasted| pasted.url.summary());
                let choose = cx.listener(move |choices: &mut Self, is_chosen: &bool, _, cx| {
                    choices.found[index].1 = *is_chosen;
                    cx.notify();
                });
                h_flex()
                    .h_8()
                    .gap_3()
                    .child(
                        Checkbox::new(("import", index))
                            .label(connection.name.clone())
                            .checked(*is_chosen)
                            .on_click(choose),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_xs()
                            .text_color(muted)
                            .children(summary),
                    )
            })
            .collect();
        let note =
            tr!("Passwords stay in the other app. Swale asks for each one when you edit the connection.");
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(muted).child(note))
            .child(div().id("found-connections").max_h(px(360.)).overflow_y_scroll().children(rows))
            .when(!self.left_out.is_empty(), |page| {
                let names = self.left_out.join(", ");
                let text =
                    tr!("Left out, because the engine or the address is not supported: %{names}", names);
                page.child(div().text_sm().text_color(muted).child(Label::new(text)))
            })
    }
}

/// None when the other tool left out something that Swale needs, such as the host.
fn as_connection(found: &Found) -> Option<Connection> {
    let product = PRODUCTS.iter().find(|product| product.scheme() == found.scheme)?;
    let url = ConnectionUrl {
        host: found.host.clone(),
        port: found.port.filter(|port| *port != product.default_port()),
        user: found.user.clone(),
        database: found.database.clone(),
        ..ConnectionUrl::new(product)
    };
    let name = if found.name.is_empty() { url.suggested_name() } else { found.name.clone() };
    let mut connection = Connection::new(name, url.to_url().ok()?);
    connection.group = found.group.clone();
    Some(connection)
}

#[cfg(test)]
mod tests {
    // Everything of the kit would bring its own `test`.
    use super::{Found, as_connection};

    #[test]
    fn imported_connections_become_urls_without_a_password() {
        let found = |scheme: &str, port| Found {
            name: "Kasa".into(),
            group: "Prod".into(),
            scheme: scheme.into(),
            host: "db.example".into(),
            port,
            user: "ayşe".into(),
            database: "kasa".into(),
        };
        let postgres = as_connection(&found("postgres", Some(5432))).unwrap();
        assert_eq!((postgres.name.as_str(), postgres.group.as_str()), ("Kasa", "Prod"));
        assert_eq!(postgres.url, "postgres://ay%C5%9Fe@db.example/kasa");
        let mariadb = as_connection(&found("mariadb", Some(3307))).unwrap();
        assert_eq!(mariadb.url, "mariadb://ay%C5%9Fe@db.example:3307/kasa");
        assert!(as_connection(&Found { host: String::new(), ..found("postgres", None) }).is_none());
        assert_ne!(postgres.id, mariadb.id);
    }
}
