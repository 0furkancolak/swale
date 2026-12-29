//! The screen that manages a database: objects, users, sizes, extensions and settings.

mod objects;
mod steps;
mod table_form;
mod upkeep;
mod users;

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup},
        input::{InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    *,
};

use super::parts::{bar, message};
use crate::db::{Engine, Server};
use objects::ObjectsView;
use upkeep::{ExtensionsView, SettingsView, SizesView};
pub(super) use upkeep::{Loading, readable_size};
use users::UsersView;

use steps::propose;
pub use table_form::TableForm;

/// Something in the database is different now, so whoever lists it should read it again.
pub struct StructureChanged;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Objects,
    Users,
    Sizes,
    Extensions,
    Settings,
}

impl Section {
    fn all(engine: Engine) -> &'static [Self] {
        match engine {
            Engine::Postgres => &[Self::Objects, Self::Users, Self::Sizes, Self::Extensions, Self::Settings],
            Engine::MySql => &[Self::Objects, Self::Users, Self::Sizes, Self::Settings],
            Engine::ClickHouse => &[Self::Sizes, Self::Settings],
            _ => &[],
        }
    }

    fn label(self) -> String {
        match self {
            Self::Objects => tr!("Objects"),
            Self::Users => tr!("Users"),
            Self::Sizes => tr!("Sizes"),
            Self::Extensions => tr!("Extensions"),
            Self::Settings => tr!("Settings"),
        }
    }
}

/// Whether there is anything to manage, so the button for it can be left out.
pub fn can_manage(engine: Engine) -> bool {
    !Section::all(engine).is_empty()
}

pub struct ManageView {
    server: Arc<Server>,
    section: Option<Section>,
    content: Option<AnyView>,
    _changes: Option<Subscription>,
}

impl EventEmitter<StructureChanged> for ManageView {}

impl ManageView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let first = Section::all(server.engine()).first().copied();
        let mut view = Self { server, section: None, content: None, _changes: None };
        if let Some(first) = first {
            view.open(first, window, cx);
        }
        view
    }

    /// Only the open section holds anything in memory.
    pub fn open(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.server.clone();
        self._changes = None;
        self.content = Some(match section {
            Section::Objects => {
                let objects = cx.new(|cx| ObjectsView::new(server, window, cx));
                self._changes =
                    Some(cx.subscribe(&objects, |_, _, StructureChanged, cx| cx.emit(StructureChanged)));
                objects.into()
            }
            Section::Users => cx.new(|cx| UsersView::new(server, window, cx)).into(),
            Section::Sizes => cx.new(|cx| SizesView::new(server, window, cx)).into(),
            Section::Extensions => cx.new(|cx| ExtensionsView::new(server, window, cx)).into(),
            Section::Settings => cx.new(|cx| SettingsView::new(server, window, cx)).into(),
        });
        self.section = Some(section);
        cx.notify();
    }
}

impl Render for ManageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(content) = self.content.clone() else {
            let detail = tr!("Swale cannot manage %{engine} yet.", engine = self.server.engine().label());
            return message(tr!("Nothing to manage"), detail, cx).into_any_element();
        };
        let sections = Section::all(self.server.engine()).iter().map(|section| {
            Button::new(section.label())
                .label(section.label())
                .selected(self.section == Some(*section))
                .on_click(cx.listener(move |view, _, window, cx| view.open(*section, window, cx)))
        });
        let header = bar(cx).child(ButtonGroup::new("sections").outline().small().children(sections));
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().child(content)).into_any_element()
    }
}

/// A text field that tells its owner about every change.
pub(super) fn text_field<Owner: 'static>(
    text: &str,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<Owner>,
    on_change: impl Fn(&mut Owner, &mut Context<Owner>) + 'static,
) -> (Entity<InputState>, Subscription) {
    let text = text.to_owned();
    let field = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(text));
    let changes = cx.subscribe(&field, move |owner, _, event, cx| {
        if let InputEvent::Change = event {
            on_change(owner, cx);
        }
    });
    (field, changes)
}

pub(super) fn text_of(field: &Entity<InputState>, cx: &App) -> String {
    field.read(cx).value().trim().to_owned()
}

/// A button that shows what is chosen and opens the other choices.
pub(super) fn picker<Owner: 'static>(
    id: impl Into<ElementId>,
    chosen: impl Into<SharedString>,
    options: Vec<String>,
    cx: &Context<Owner>,
    on_pick: impl Fn(&mut Owner, String, &mut Window, &mut Context<Owner>) + 'static,
) -> AnyElement {
    let owner = cx.weak_entity();
    let on_pick = Rc::new(on_pick);
    let chosen = chosen.into();
    Button::new(id)
        .outline()
        .small()
        .label(chosen.clone())
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            let menu = menu.min_w(px(160.)).max_h(px(360.)).scrollable(true);
            options.iter().fold(menu, |menu, option| {
                let (owner, on_pick, picked) = (owner.clone(), on_pick.clone(), option.clone());
                let item = PopupMenuItem::new(option.clone()).checked(*option == *chosen).on_click(
                    move |_, window, cx| {
                        _ = owner.update(cx, |owner, cx| on_pick(owner, picked.clone(), window, cx));
                    },
                );
                menu.item(item)
            })
        })
        .into_any_element()
}

/// The small heading above a part of a form.
pub(super) fn heading(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_xs().text_color(cx.theme().muted_foreground).child(text.into())
}
