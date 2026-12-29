//! The name of the open connection at the top of the sidebar, with the menu that leads to the others.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    approval::EnvironmentBadge,
    keys::NewConnection,
    parts::{color_dot, logo_of, render_logo},
    workspace::Workspace,
};
use crate::{connections::Connection, guard::Place, practice};

pub struct ConnectionSwitch {
    connection: Connection,
    /// None for a connection that nobody marked.
    badge: Option<Entity<EnvironmentBadge>>,
    workspace: WeakEntity<Workspace>,
}

impl ConnectionSwitch {
    pub fn new(place: Place, workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let connection = place.connection.clone();
        let is_marked = connection.environment.is_some() || is_practice(&connection);
        let badge = is_marked.then(|| cx.new(|cx| EnvironmentBadge::new(place, cx)));
        Self { connection, badge, workspace }
    }

    fn build_menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
        let item = |label: SharedString,
                    run: fn(&mut Workspace, Connection, &mut Window, &mut Context<Workspace>),
                    connection: &Connection| {
            let (workspace, connection) = (self.workspace.clone(), connection.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                _ = workspace.update(cx, |workspace, cx| run(workspace, connection.clone(), window, cx));
            })
        };
        let connections =
            self.workspace.read_with(cx, |workspace, _| workspace.connections().to_vec()).unwrap_or_default();
        let current = &self.connection;
        let mut menu = menu.min_w(px(240.)).max_h(px(480.)).scrollable(true);
        for connection in &connections {
            let opens = item(connection.name.clone().into(), Workspace::open, connection);
            menu = menu.item(opens.checked(connection.id == current.id));
        }
        menu = menu
            .separator()
            .item(
                PopupMenuItem::new(tr!("Add connection…"))
                    .icon(IconName::Plus)
                    .action(Box::new(NewConnection)),
            )
            .item(
                item(
                    tr!("Edit connection…").into(),
                    |workspace, connection, window, cx| workspace.open_form(Some(connection), window, cx),
                    current,
                )
                .icon(IconName::Pencil),
            );
        if is_practice(current) {
            menu = menu
                .item(
                    item(
                        tr!("Duplicate").into(),
                        |workspace, connection, window, cx| {
                            workspace.duplicate_practice(&connection, window, cx)
                        },
                        current,
                    )
                    .icon(IconName::Copy),
                )
                .item(
                    item(tr!("Start over…").into(), Workspace::confirm_starting_over, current)
                        .icon(IconName::Undo2),
                );
        }
        menu.separator().item(
            item(
                tr!("Close").into(),
                |workspace, _, window, cx| workspace.show_connections(window, cx),
                current,
            )
            .icon(IconName::X),
        )
    }
}

fn is_practice(connection: &Connection) -> bool {
    practice::path_of(&connection.url).is_some()
}

impl Render for ConnectionSwitch {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_badge = self.badge.is_some();
        let name = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(div().min_w_0().truncate().text_sm().font_medium().child(self.connection.name.clone()))
            .children(self.connection.color.map(color_dot));
        let row = h_flex()
            .size_full()
            .min_w_0()
            .gap(px(10.))
            .child(render_logo(&logo_of(&self.connection.url), cx).size_5().text_color(cx.theme().foreground))
            // Leaves the lower line to the badge, which is a button of its own.
            .child(div().flex_1().min_w_0().when(has_badge, |this| this.pb(px(17.))).child(name))
            .child(Icon::new(IconName::ChevronsUpDown).size_4().text_color(crate::theme::faint()));
        let switch = cx.entity().downgrade();
        let button = Button::new("connection-menu")
            .ghost()
            .w_full()
            .h(px(44.))
            .px_2()
            .accessibility_label(tr!("Connection %{connection}", connection = self.connection.name))
            .child(row)
            .dropdown_menu(move |menu, _, cx| match switch.upgrade() {
                Some(switch) => switch.read(cx).build_menu(menu, cx),
                None => menu,
            });
        let badge =
            self.badge.clone().map(|badge| div().absolute().left(px(31.)).bottom(px(3.)).child(badge));
        div().relative().flex_shrink_0().w_full().h(px(44.)).mb_2().child(button).children(badge)
    }
}
