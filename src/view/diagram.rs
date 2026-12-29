//! Diagrams: of a connected database, and of a design that a person writes or draws.

mod canvas;
mod changes;
mod claude_bar;
mod design;
mod export;
mod paint;
mod tools;

use std::{fs, path::Path, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result, ensure};
use gpui_kit::{
    assets::IconName,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
        v_flex,
    },
    *,
};

pub use self::{
    canvas::Canvas,
    changes::{ChangesView, StructureChanged},
    design::DesignView,
};
use self::{
    canvas::CanvasEvent,
    export::{Exported, Format, export, export_menu},
    tools::{Tools, tools_strip},
};
use super::{
    browser::ConnectionLost,
    parts::{bar, message, retry_button},
    workbench::Tool,
};
use crate::{
    db::Server,
    diagram::{
        dbml,
        drawing::Drawing,
        read::{Database, as_new_design, read_database},
        sql_file::{FromSql, read_sql},
        store::{self, SavedDesign, load_places, save_places},
    },
    runtime,
};

enum Shown {
    Reading(#[expect(dead_code, reason = "dropping it stops the work")] Task<()>),
    Failed(String),
    Database { database: Database, tools: Entity<Tools>, _moved: Subscription },
    Design { view: Entity<DesignView>, _events: [Subscription; 2] },
}

/// Either the diagram of the open database or one design, with a menu to change between them.
pub struct DiagramScreen {
    /// None when a design is opened without a connection.
    server: Option<Arc<Server>>,
    /// Names the saved positions, so it must be the same each time for the same database.
    place: String,
    shown: Shown,
}

/// A file that becomes a design.
struct ReadFile {
    name: String,
    text: String,
    /// What the design does not have, when it came from SQL.
    left_out: Option<String>,
}

impl ReadFile {
    /// A dump with rows can be far larger than its tables.
    const MAX_BYTES: u64 = 50 * 1024 * 1024;

    fn read(file: &Path) -> Result<Self> {
        let size = fs::metadata(file)?.len();
        ensure!(
            size <= Self::MAX_BYTES,
            said!("This file has more than 50 MB. Export the structure without rows")
        );
        let text = fs::read_to_string(file).context(said!("This file is not text"))?;
        let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        if !file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) {
            // The design says itself in which line it cannot be read.
            return Ok(Self { name, text, left_out: None });
        }
        let FromSql { design, notices } = read_sql(&text)?;
        let left_out = (!notices.is_empty()).then(|| {
            let more = notices.len().saturating_sub(5);
            let more = if more > 0 { tr!("\nand %{more} more", more) } else { String::new() };
            notices.iter().take(5).cloned().collect::<Vec<_>>().join("\n") + &more
        });
        Ok(Self { name, text: dbml::write(&design), left_out })
    }
}

/// The diagram as a tab. `place` names the saved positions, such as "connection id/database".
pub fn page(
    place: String,
    on_structure_changed: impl Fn(&mut Window, &mut App) + 'static,
    on_connection_lost: impl Fn(&mut App) + 'static,
) -> Tool {
    let on_structure_changed = Rc::new(on_structure_changed);
    let on_connection_lost = Rc::new(on_connection_lost);
    let make = move |server: Arc<Server>, window: &mut Window, cx: &mut App| {
        let screen = cx.new(|cx| DiagramScreen::of_database(server, place.clone(), window, cx));
        let on_structure_changed = on_structure_changed.clone();
        let changed = move |_, _: &StructureChanged, window: &mut Window, cx: &mut App| {
            on_structure_changed(window, cx);
        };
        window.subscribe(&screen, cx, changed).detach();
        let on_connection_lost = on_connection_lost.clone();
        cx.subscribe(&screen, move |_, _: &ConnectionLost, cx| on_connection_lost(cx)).detach();
        AnyView::from(screen)
    };
    Tool { key: "diagram", title: phrase!("Diagram"), icon: IconName::Workflow, make: Rc::new(make) }
}

impl EventEmitter<ConnectionLost> for DiagramScreen {}
impl EventEmitter<StructureChanged> for DiagramScreen {}

impl DiagramScreen {
    pub fn of_database(server: Arc<Server>, place: String, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let shown = Shown::Failed(String::new());
        let mut screen = Self { server: Some(server), place, shown };
        screen.read(cx);
        screen
    }

    pub fn of_design(design: SavedDesign, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shown = Shown::Failed(String::new());
        let mut screen = Self { server: None, place: String::new(), shown };
        screen.open_design(design, window, cx);
        screen
    }

    /// The canvas on screen. For tests.
    pub fn canvas(&self, cx: &App) -> Option<Entity<Canvas>> {
        match &self.shown {
            Shown::Database { tools, .. } => Some(tools.read(cx).canvas().clone()),
            Shown::Design { view, .. } => Some(view.read(cx).canvas(cx)),
            Shown::Reading(_) | Shown::Failed(_) => None,
        }
    }

    pub fn design(&self) -> Option<&Entity<DesignView>> {
        if let Shown::Design { view, .. } = &self.shown { Some(view) } else { None }
    }

    // The database

    /// Reads the structure again, and keeps the positions.
    pub fn read(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else { return };
        let database = runtime::spawn(cx, {
            let server = server.clone();
            async move { read_database(&server).await }
        });
        let task = cx.spawn(async move |screen, cx| {
            let database = database.await;
            _ = screen.update(cx, |screen, cx| {
                match database {
                    Ok(database) => screen.show_database(database, cx),
                    Err(error) => {
                        screen.shown = Shown::Failed(format!("{error:#}"));
                        if server.is_closed() {
                            cx.emit(ConnectionLost);
                        }
                    }
                }
                cx.notify();
            });
        });
        self.shown = Shown::Reading(task);
        cx.notify();
    }

    /// A design stays as it is, because the person or Claude may be in the middle of a change to it.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.design().is_none() {
            self.read(cx);
        }
    }

    fn show_database(&mut self, database: Database, cx: &mut Context<Self>) {
        let drawing = Drawing::of_design(&database.design, &load_places(&self.places_name()));
        let canvas = cx.new(|cx| Canvas::new(drawing, false, cx));
        let moved = cx.subscribe(&canvas, |screen, canvas, event, cx| {
            if let CanvasEvent::Moved = event {
                let (name, places) = (screen.places_name(), canvas.read(cx).drawing().places());
                // The next move saves them again, so nobody has to hear about it.
                drop(runtime::spawn_blocking(cx, move || save_places(&name, &places)));
            }
        });
        let tools = cx.new(|cx| Tools::new(canvas, cx));
        self.shown = Shown::Database { database, tools, _moved: moved };
    }

    fn places_name(&self) -> String {
        format!("database/{}", self.place)
    }

    // Designs

    pub fn open_design(&mut self, design: SavedDesign, window: &mut Window, cx: &mut Context<Self>) {
        let text = match design.read() {
            Ok(text) => text,
            Err(error) => {
                window.push_notification(Notification::error(format!("{error:#}")), cx);
                return;
            }
        };
        let server = self.server.clone();
        let view = cx.new(|cx| DesignView::new(design, text, server, window, cx));
        let closed = cx.subscribe(&view, |screen, _, design::Closed, cx| screen.leave_design(cx));
        let changed = cx.subscribe(&view, |_, _, StructureChanged, cx| cx.emit(StructureChanged));
        self.shown = Shown::Design { view, _events: [closed, changed] };
        cx.notify();
    }

    /// `text` is what the design starts with.
    fn create_design(&mut self, name: &str, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        match store::create(name, text) {
            Ok(design) => self.open_design(design, window, cx),
            Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
        }
    }

    pub fn create_from_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Shown::Database { database, tools, .. } = &self.shown else { return };
        let mut design = as_new_design(database);
        design.database_type = database.dialect.map(|dialect| dialect.label().to_owned());
        let places = tools.read(cx).canvas().read(cx).drawing().places();
        let name = self.place.rsplit('/').next().unwrap_or_default().to_owned();
        match store::create(&name, &dbml::write(&design)) {
            Ok(saved) => {
                // Without them the tables are only placed anew.
                _ = save_places(&saved.places_name(), &places);
                self.open_design(saved, window, cx);
            }
            Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
        }
    }

    /// Makes a design from a file of the person, which stays as it is.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("Open").into()),
        });
        cx.spawn_in(window, async move |screen, cx| {
            // Err when the dialog went away, which is a no like any other.
            let Ok(Ok(Some(files))) = chosen.await else { return };
            let Some(file) = files.into_iter().next() else { return };
            let read = cx.background_spawn(async move { ReadFile::read(&file) }).await;
            _ = screen.update_in(cx, |screen, window, cx| match read {
                Ok(read) => {
                    screen.create_design(&read.name, &read.text, window, cx);
                    if let Some(left_out) = read.left_out {
                        window.push_notification(Notification::warning(left_out), cx);
                    }
                }
                Err(error) => window.push_notification(Notification::error(format!("{error:#}")), cx),
            });
        })
        .detach();
    }

    fn leave_design(&mut self, cx: &mut Context<Self>) {
        if self.server.is_some() {
            self.read(cx);
        } else {
            self.shown = Shown::Failed(tr!("This design is in the trash."));
            cx.notify();
        }
    }

    // Rendering

    fn render_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let screen = cx.entity().downgrade();
        let has_server = self.server.is_some();
        let has_database = matches!(self.shown, Shown::Database { .. });
        let current = self.design().map(|view| view.read(cx).name());
        let label = current.clone().unwrap_or_else(|| tr!("Database"));
        Button::new("diagram-menu").ghost().small().label(label).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let on_click = |action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                    let screen = screen.clone();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        _ = screen.update(cx, |screen, cx| action(screen, window, cx));
                    }
                };
                let mut menu = menu.min_w(px(220.)).max_h(px(420.)).scrollable(true);
                if has_server {
                    let item = PopupMenuItem::new(tr!("Database")).checked(current.is_none());
                    menu = menu.item(item.on_click(on_click(|screen, _, cx| screen.read(cx)))).separator();
                }
                // Read when the menu opens, so a design made elsewhere is there.
                for design in store::list().unwrap_or_default() {
                    let screen = screen.clone();
                    let item = PopupMenuItem::new(design.name()).checked(Some(design.name()) == current);
                    menu = menu.item(item.on_click(move |_, window, cx| {
                        let design = design.clone();
                        _ = screen.update(cx, |screen, cx| screen.open_design(design, window, cx));
                    }));
                }
                menu = menu.separator().item(
                    PopupMenuItem::new(tr!("New design")).icon(IconName::Plus).on_click(on_click(
                        |screen, window, cx| screen.create_design(&tr!("Untitled"), "", window, cx),
                    )),
                );
                menu = menu.item(
                    PopupMenuItem::new(tr!("Open DBML or SQL…"))
                        .icon(IconName::FolderOpen)
                        .on_click(on_click(Self::open_file)),
                );
                if has_database {
                    let item = PopupMenuItem::new(tr!("New design from this database")).icon(IconName::Copy);
                    menu = menu.item(item.on_click(on_click(Self::create_from_database)));
                }
                menu
            },
        )
    }

    fn render_database(
        &self,
        database: &Database,
        tools: &Entity<Tools>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if database.design.tables.is_empty() {
            return message(tr!("This database has no tables"), "", cx).into_any_element();
        }
        tools.read(cx).canvas().clone().into_any_element()
    }
}

impl Render for DiagramScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let menu = self.render_menu(cx);
        let (strip, content) = match &self.shown {
            // It has its own strip, because it has more to offer.
            Shown::Design { view, .. } => {
                let menu = menu.into_any_element();
                return v_flex().size_full().child(view.update(cx, |view, cx| view.render_with(menu, cx)));
            }
            Shown::Reading(_) => (None, message("", "", cx).child(Spinner::new()).into_any_element()),
            Shown::Failed(error) => {
                let retry = retry_button(cx.listener(|screen, _, _, cx| screen.read(cx)));
                let content = message(tr!("No diagram"), error.clone(), cx);
                let content = if self.server.is_some() { content.child(retry) } else { content };
                (None, content.into_any_element())
            }
            Shown::Database { database, tools, .. } => {
                // Without a table there is nothing that could be missing from it.
                let notices: &[String] =
                    if database.design.tables.is_empty() { &[] } else { &database.notices };
                let notices = tools::render_notices(notices, cx);
                let exported = export_menu(cx.entity().downgrade(), Self::export);
                let strip = tools_strip(tools).children(notices).child(exported);
                (Some(strip), self.render_database(database, tools, cx))
            }
        };
        let strip = bar(cx).pl_1().child(menu).children(strip);
        v_flex().size_full().child(strip).child(div().flex_1().min_h_0().child(content))
    }
}

impl DiagramScreen {
    fn export(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let Shown::Database { database, tools, .. } = &self.shown else { return };
        let exported = Exported {
            name: self.place.rsplit('/').next().unwrap_or("diagram").to_owned(),
            drawing: Drawing::clone(tools.read(cx).canvas().read(cx).drawing()),
            design: database.design.clone(),
            text: dbml::write(&database.design),
            dialect: database.dialect,
        };
        export(exported, format, window, cx);
    }
}
