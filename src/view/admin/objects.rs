//! What is in the database, and creating, renaming, editing and dropping it.

use std::{ops::Range, sync::Arc};

use anyhow::Result;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Input, InputState},
        label::Label,
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel},
        v_flex,
    },
    *,
};

use super::{
    super::parts::{bar, error_text, message},
    Loading, StructureChanged, TableForm, heading, picker, propose, text_field, text_of,
};
use crate::{
    admin::{
        Step,
        objects::{self, Dependents, Kind, Object, Sequence},
    },
    db::{Engine, Server},
    runtime,
};

struct Listed {
    objects: Vec<Object>,
    sequences: Vec<Sequence>,
}

enum Detail {
    Nothing,
    /// The form for a new or an existing table.
    Table(Entity<TableForm>),
    New {
        kind: Kind,
        schema: String,
        query: Entity<EditorState>,
    },
    Existing {
        object: Object,
        definition: Definition,
        next_value: Entity<InputState>,
    },
}

enum Definition {
    /// This kind has no text to edit.
    None,
    Reading(#[allow(dead_code, reason = "dropping it ends the reading")] Task<()>),
    Read {
        original: String,
        editor: Entity<EditorState>,
        /// MySQL dropped the old one and refused the new text, so there is nothing left to drop.
        is_gone: bool,
    },
    Failed(String),
}

pub struct ObjectsView {
    server: Arc<Server>,
    objects: Vec<Object>,
    sequences: Vec<Sequence>,
    /// Indices into `objects`.
    shown: Vec<usize>,
    loading: Loading,
    search: Entity<InputState>,
    name: Entity<InputState>,
    detail: Detail,
    error: Option<String>,
    _typing: [Subscription; 2],
    _table_changes: Option<Subscription>,
}

impl EventEmitter<StructureChanged> for ObjectsView {}

impl ObjectsView {
    pub fn new(server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (search, searching) =
            text_field("", tr!("Find"), window, cx, |view: &mut Self, cx| view.filter(cx));
        let (name, naming) = text_field("", tr!("Name"), window, cx, |_: &mut Self, cx| cx.notify());
        let mut view = Self {
            server,
            objects: Vec::new(),
            sequences: Vec::new(),
            shown: Vec::new(),
            loading: Loading::Done,
            search,
            name,
            detail: Detail::Nothing,
            error: None,
            _typing: [searching, naming],
            _table_changes: None,
        };
        view.read(cx);
        view
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let read = runtime::spawn(cx, async move { list_everything(&server).await });
        self.loading = Loading::Reading(cx.spawn(async move |view, cx| {
            let read = read.await;
            _ = view.update(cx, |view, cx| {
                view.loading = match read {
                    Ok(listed) => {
                        view.show(listed);
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                view.filter(cx);
            });
        }));
        cx.notify();
    }

    fn show(&mut self, listed: Listed) {
        self.objects = listed.objects;
        self.sequences = listed.sequences;
        let Detail::Existing { object, definition, .. } = &mut self.detail else { return };
        let is_there = self.objects.contains(object);
        match definition {
            // What was typed must survive, because the server may no longer have it.
            Definition::Read { is_gone, .. } => *is_gone = !is_there,
            _ if !is_there => self.detail = Detail::Nothing,
            _ => {}
        }
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let wanted = text_of(&self.search, cx).to_lowercase();
        let matches = |object: &Object| {
            object.name.to_lowercase().contains(&wanted) || object.schema.to_lowercase().contains(&wanted)
        };
        let shown = self.objects.iter().enumerate().filter(|(_, object)| matches(object));
        self.shown = shown.map(|(index, _)| index).collect();
        cx.notify();
    }

    fn schemas(&self) -> Vec<String> {
        let schemas = self.objects.iter().filter(|object| object.kind == Kind::Schema);
        schemas.map(|schema| schema.name.clone()).collect()
    }

    fn usual_schema(&self) -> String {
        let schemas = self.schemas();
        let usual = schemas.iter().find(|schema| *schema == "public").or(schemas.first());
        usual.cloned().unwrap_or_default()
    }

    // Opening

    fn open_table(&mut self, name: Option<(String, String)>, window: &mut Window, cx: &mut Context<Self>) {
        let (server, schemas, usual) = (self.server.clone(), self.schemas(), self.usual_schema());
        let form = cx.new(|cx| TableForm::new(server, name, schemas, usual, window, cx));
        self._table_changes = Some(cx.subscribe(&form, |view, _, StructureChanged, cx| view.changed(cx)));
        self.detail = Detail::Table(form);
        self.error = None;
        cx.notify();
    }

    fn open_new(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        self.set_name("", window, cx);
        self.name.update(cx, |name, cx| name.focus(window, cx));
        let query = new_editor("", window, cx);
        self.detail = Detail::New { kind, schema: self.usual_schema(), query };
        self.error = None;
        cx.notify();
    }

    fn open_object(&mut self, object: Object, window: &mut Window, cx: &mut Context<Self>) {
        self.set_name(&object.name, window, cx);
        self.error = None;
        let definition = if object.kind.has_definition() {
            let (server, wanted) = (self.server.clone(), object.clone());
            let read = runtime::spawn(cx, async move { objects::definition(&server, &wanted).await });
            Definition::Reading(cx.spawn_in(window, async move |view, cx| {
                let read = read.await;
                _ = view.update_in(cx, |view, window, cx| view.show_definition(read, window, cx));
            }))
        } else {
            Definition::None
        };
        let next_value = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("Next value")));
        self.detail = Detail::Existing { object, definition, next_value };
        cx.notify();
    }

    fn show_definition(&mut self, read: Result<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::Existing { definition, .. } = &mut self.detail else { return };
        *definition = match read {
            Ok(original) => {
                let editor = new_editor(&original, window, cx);
                Definition::Read { original, editor, is_gone: false }
            }
            Err(error) => Definition::Failed(format!("{error:#}")),
        };
        cx.notify();
    }

    fn set_name(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |field, cx| field.set_value(name.to_owned(), window, cx));
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(StructureChanged);
        self.read(cx);
    }

    // Changing

    /// Asks for approval, and reads everything again whatever happened.
    fn change(
        &mut self,
        steps: Result<Vec<Step>>,
        destroyed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let steps = match steps {
            Ok(steps) => steps,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                return cx.notify();
            }
        };
        self.error = None;
        let view = cx.weak_entity();
        propose(&self.server, steps, destroyed, window, cx, move |result, window, cx| {
            let has_worked = result.is_ok();
            _ = view.update(cx, |view, cx| {
                if has_worked {
                    on_done(view, window, cx);
                }
                view.changed(cx);
            });
        });
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::New { kind, schema, query } = &self.detail else { return };
        let schema = if matches!(kind, Kind::Database | Kind::Schema) { "" } else { schema };
        let object = Object::new(*kind, schema, &text_of(&self.name, cx));
        let steps = objects::create(self.server.engine(), &object, &query.read(cx).value());
        self.change(steps, None, window, cx, move |view, window, cx| view.open_object(object, window, cx));
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::Existing { object, .. } = &self.detail else { return };
        let name = text_of(&self.name, cx);
        let steps = objects::rename(self.server.engine(), object, &name);
        let renamed = Object { name, ..object.clone() };
        self.change(steps, None, window, cx, move |view, window, cx| view.open_object(renamed, window, cx));
    }

    fn drop_object(&mut self, dependents: Dependents, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::Existing { object, .. } = &self.detail else { return };
        let steps = objects::drop(self.server.engine(), object, dependents);
        let name = object.name.clone();
        self.change(Ok(steps), Some(name), window, cx, |view, _, _| view.detail = Detail::Nothing);
    }

    fn save_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::Existing { object, definition: Definition::Read { editor, is_gone, .. }, .. } =
            &self.detail
        else {
            return;
        };
        let (object, text) = (object.clone(), editor.read(cx).value().to_string());
        let steps = if *is_gone {
            Ok(vec![Step::quick(text.trim())])
        } else {
            objects::replace(self.server.engine(), &object, &text)
        };
        let name = object.name.clone();
        self.change(steps, Some(name), window, cx, move |view, window, cx| {
            view.open_object(object, window, cx);
        });
    }

    fn restore_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::Existing { definition: Definition::Read { original, editor, .. }, .. } = &self.detail
        else {
            return;
        };
        editor.update(cx, |editor, cx| editor.replace_all(original.clone(), window, cx));
        cx.notify();
    }

    fn restart_sequence(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Detail::Existing { object, next_value, .. } = &self.detail else { return };
        let Ok(next_value) = text_of(next_value, cx).parse() else {
            self.error = Some(tr!("The next value has to be a whole number"));
            return cx.notify();
        };
        let steps = objects::restart_sequence(&object.schema, &object.name, next_value);
        self.change(Ok(steps), None, window, cx, |_, _, _| {});
    }

    // Rendering

    fn render_new_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let kinds = Kind::creatable(self.server.engine());
        Button::new("new-object").ghost().small().label(tr!("New")).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let table_view = view.clone();
                let table = PopupMenuItem::new(tr!("Table")).on_click(move |_, window, cx| {
                    _ = table_view.update(cx, |view, cx| view.open_table(None, window, cx));
                });
                kinds.iter().fold(menu.item(table), |menu, kind| {
                    let view = view.clone();
                    menu.item(PopupMenuItem::new(tr!(kind.label())).on_click(move |_, window, cx| {
                        _ = view.update(cx, |view, cx| view.open_new(*kind, window, cx));
                    }))
                })
            },
        )
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = cx.theme();
        let (selected_color, hovered_color, muted) =
            (theme.list_active, theme.list_hover, theme.muted_foreground);
        let has_schemas = self.server.engine() == Engine::Postgres;
        let rows = range.filter_map(|row| {
            let object = self.objects.get(*self.shown.get(row)?)?.clone();
            let is_open = matches!(&self.detail, Detail::Existing { object: open, .. } if *open == object);
            let name = if object.schema.is_empty() || object.schema == "public" || !has_schemas {
                object.name.clone()
            } else {
                format!("{}.{}", object.schema, object.name)
            };
            let kind = tr!(object.kind.label());
            let row = h_flex()
                .id(row)
                .role(Role::Button)
                .aria_label(format!("{kind} {name}"))
                .h_7()
                .w_full()
                .px_3()
                .gap_2()
                .text_sm()
                .hover(move |row| row.bg(hovered_color))
                .child(div().flex_1().min_w_0().truncate().child(Label::new(name).id(("object-name", row))))
                .child(div().flex_shrink_0().text_xs().text_color(muted).child(kind))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_object(object.clone(), window, cx);
                }));
            Some(if is_open { row.bg(selected_color) } else { row }.into_any_element())
        });
        rows.collect()
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let search = Input::new(&self.search).id("find-object").aria_label(tr!("Find an object")).small();
        let content = self.loading.render(cx).unwrap_or_else(|| {
            uniform_list("objects", self.shown.len(), cx.processor(Self::render_rows))
                .size_full()
                .into_any_element()
        });
        v_flex()
            .size_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(bar(cx).child(search.cleanable(true)).child(self.render_new_menu(cx)))
            .child(div().flex_1().min_h_0().child(content))
    }

    fn render_error(&self, cx: &App) -> Option<Div> {
        let error = self.error.clone()?;
        Some(div().flex_shrink_0().px_3().py_2().child(error_text("object-error", error, cx)))
    }

    fn render_new(
        &self,
        kind: Kind,
        schema: &str,
        query: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_in_schema = matches!(kind, Kind::View | Kind::Sequence);
        let schemas = (is_in_schema && self.server.engine() == Engine::Postgres).then(|| {
            picker("schema", schema.to_owned(), self.schemas(), cx, |view, picked, _, cx| {
                if let Detail::New { schema, .. } = &mut view.detail {
                    *schema = picked;
                }
                cx.notify();
            })
        });
        let create = Button::new("create")
            .primary()
            .small()
            .label(tr!("Review"))
            .disabled(text_of(&self.name, cx).is_empty())
            .on_click(cx.listener(|view, _, window, cx| view.create(window, cx)));
        let header = bar(cx)
            .child(div().flex_shrink_0().child(tr!("New %{kind}", kind = kind.noun())))
            .children(schemas)
            .child(Input::new(&self.name).id("object-name").aria_label(tr!("Name")).small().max_w(px(280.)))
            .child(div().flex_1())
            .child(create);
        let query = (kind == Kind::View).then(|| {
            v_flex()
                .flex_1()
                .min_h_0()
                .child(heading(tr!("SELECT that fills the view"), cx).px_3().py_2())
                .child(div().flex_1().min_h_0().child(Editor::new(query).bordered(false).size_full()))
        });
        v_flex().size_full().child(header).children(self.render_error(cx)).children(query).into_any_element()
    }

    fn render_drop_menu(&self, object: &Object, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        let can_drop_dependents = self.server.engine() == Engine::Postgres && object.kind != Kind::Database;
        Button::new("drop").ghost().small().label(tr!("Drop")).dropdown_caret(true).dropdown_menu(
            move |menu, _, _| {
                let item = |label: String, dependents: Dependents| {
                    let view = view.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        _ = view.update(cx, |view, cx| view.drop_object(dependents, window, cx));
                    })
                };
                let menu = menu.item(item(tr!("Drop"), Dependents::Refuse));
                if !can_drop_dependents {
                    return menu;
                }
                menu.item(item(tr!("Drop with everything that uses it"), Dependents::DropToo))
            },
        )
    }

    fn render_existing(
        &self,
        object: &Object,
        definition: &Definition,
        next_value: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let new_name = text_of(&self.name, cx);
        let is_renamed = !new_name.is_empty() && new_name != object.name;
        let can_rename = objects::rename(self.server.engine(), object, &format!("{}_", object.name)).is_ok();
        let rename = can_rename.then(|| {
            Button::new("rename")
                .ghost()
                .small()
                .label(tr!("Rename"))
                .disabled(!is_renamed)
                .on_click(cx.listener(|view, _, window, cx| view.rename(window, cx)))
        });
        let edit_table = (object.kind == Kind::Table).then(|| {
            let name = (object.schema.clone(), object.name.clone());
            Button::new("edit-table")
                .primary()
                .small()
                .icon(IconName::Pencil)
                .label(tr!("Edit table"))
                .on_click(
                    cx.listener(move |view, _, window, cx| view.open_table(Some(name.clone()), window, cx)),
                )
        });
        let name = Input::new(&self.name).id("object-name").aria_label(tr!("Name")).small().max_w(px(280.));
        let header = bar(cx)
            .child(div().flex_shrink_0().child(tr!(object.kind.label())))
            .child(name.disabled(!can_rename))
            .children(rename)
            .child(div().flex_1())
            .child(self.render_drop_menu(object, cx))
            .children(edit_table);
        let content = match definition {
            Definition::None => self.render_facts(object, next_value, cx),
            Definition::Reading(_) => div().into_any_element(),
            Definition::Failed(error) => {
                message(tr!("The definition could not be read"), error.clone(), cx).into_any_element()
            }
            Definition::Read { original, editor, is_gone } => {
                self.render_definition(original, editor, *is_gone, cx)
            }
        };
        v_flex()
            .size_full()
            .child(header)
            .children(self.render_error(cx))
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn render_facts(
        &self,
        object: &Object,
        next_value: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sequence =
            self.sequences.iter().find(|item| item.schema == object.schema && item.name == object.name);
        let Some(sequence) = sequence else { return div().into_any_element() };
        let last_value = sequence.last_value.clone().unwrap_or_else(|| tr!("Not used yet"));
        let facts = [
            (tr!("Last value"), last_value.to_owned()),
            (tr!("Step"), sequence.increment.clone()),
            (tr!("Highest value"), sequence.maximum.clone()),
        ];
        let facts = facts.map(|(label, value)| {
            h_flex()
                .h_7()
                .gap_2()
                .child(div().w(px(120.)).text_color(cx.theme().muted_foreground).child(label))
                .child(value)
        });
        let restart = h_flex()
            .pt_2()
            .gap_2()
            .child(Input::new(next_value).id("next-value").aria_label(tr!("Next value")).small().w(px(160.)))
            .child(
                Button::new("restart")
                    .outline()
                    .small()
                    .label(tr!("Restart"))
                    .on_click(cx.listener(|view, _, window, cx| view.restart_sequence(window, cx))),
            );
        v_flex().px_3().py_2().text_sm().children(facts).child(restart).into_any_element()
    }

    fn render_definition(
        &self,
        original: &str,
        editor: &Entity<EditorState>,
        is_gone: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_edited = *editor.read(cx).value() != *original;
        let engine = self.server.engine();
        let has_no_replace = !original.to_ascii_uppercase().starts_with("CREATE OR REPLACE");
        let note = if is_gone {
            Some(tr!("The server no longer has this object. Its last text is here and can be saved again."))
        } else if engine == Engine::MySql && has_no_replace {
            Some(tr!("MySQL drops the old one before it makes the new one, so there is a moment without it."))
        } else {
            None
        };
        let footer = bar(cx)
            .border_b_0()
            .border_t_1()
            .child(div().flex_1().min_w_0().text_color(cx.theme().muted_foreground).children(note))
            .child(
                Button::new("restore-text")
                    .ghost()
                    .small()
                    .label(tr!("Undo edits"))
                    .disabled(!is_edited)
                    .on_click(cx.listener(|view, _, window, cx| view.restore_text(window, cx))),
            )
            .child(
                Button::new("save-definition")
                    .primary()
                    .small()
                    .label(tr!("Review"))
                    .disabled(!is_edited && !is_gone)
                    .on_click(cx.listener(|view, _, window, cx| view.save_definition(window, cx))),
            );
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(Editor::new(editor).bordered(false).size_full()))
            .child(footer)
            .into_any_element()
    }
}

impl Render for ObjectsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = match &self.detail {
            Detail::Nothing => {
                message(tr!("Nothing is open"), tr!("Choose an object to rename, edit or drop it."), cx)
                    .into_any_element()
            }
            Detail::Table(form) => form.clone().into_any_element(),
            Detail::New { kind, schema, query } => self.render_new(*kind, schema, query, cx),
            Detail::Existing { object, definition, next_value } => {
                self.render_existing(object, definition, next_value, cx)
            }
        };
        h_resizable("objects-split")
            .child(
                resizable_panel().size(px(300.)).size_range(px(200.)..px(520.)).child(self.render_list(cx)),
            )
            .child(resizable_panel().child(detail))
    }
}

async fn list_everything(server: &Server) -> Result<Listed> {
    let mut found = Vec::new();
    for database in server.databases().await? {
        found.push(Object::new(Kind::Database, "", &database));
    }
    found.extend(objects::list(server).await?);
    let sequences = match server.engine() {
        Engine::Postgres => objects::sequences(server).await?,
        _ => Vec::new(),
    };
    Ok(Listed { objects: found, sequences })
}

fn new_editor(text: &str, window: &mut Window, cx: &mut Context<ObjectsView>) -> Entity<EditorState> {
    let text = text.to_owned();
    let editor = cx.new(|cx| {
        EditorState::new(window, cx).language("sql").folding(false).indent_guides(false).default_value(text)
    });
    // The buttons below depend on whether something was typed.
    cx.observe(&editor, |_, _, cx| cx.notify()).detach();
    editor
}
