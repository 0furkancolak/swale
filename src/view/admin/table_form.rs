//! The form that creates or changes a table. The SQL it means is always below it.

use std::sync::Arc;

use anyhow::Result;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState},
        resizable::{resizable_panel, v_resizable},
        v_flex,
    },
    *,
};

use super::{
    super::parts::{bar, error_text},
    Loading, StructureChanged, heading, picker, propose,
    steps::render_steps,
    text_field, text_of,
};
use crate::{
    admin::table::{
        self, Edited, IndexBuild, Planned, default_of_text, index_parts_of_text, names_of_text, plan,
        text_of_default, text_of_index_parts,
    },
    db::{Engine, Server},
    diagram::{
        model::{Action, Column, End, Index, IndexPart, IndexValue, Name, Relation, RelationKind},
        sql::Dialect,
    },
    runtime,
};

const NAME_WIDTH: f32 = 180.;
const TYPE_WIDTH: f32 = 160.;
const DEFAULT_WIDTH: f32 = 140.;
const FLAG_WIDTH: f32 = 64.;

/// A text field that is planned again after every key.
struct Field {
    state: Entity<InputState>,
    _typing: Subscription,
}

impl Field {
    fn new(
        text: &str,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<TableForm>,
    ) -> Self {
        let (state, typing) =
            text_field(text, placeholder, window, cx, |form: &mut TableForm, cx| form.plan(cx));
        Self { state, _typing: typing }
    }

    fn text(&self, cx: &App) -> String {
        text_of(&self.state, cx)
    }

    fn input(&self, id: impl Into<ElementId>, label: impl Into<SharedString>) -> Input {
        Input::new(&self.state).id(id).aria_label(label).small()
    }
}

struct ColumnRow {
    /// The column as it is on the server. None for a new one.
    original: Option<Column>,
    name: Field,
    data_type: Field,
    default: Field,
    note: Field,
    is_required: bool,
    increments: bool,
}

struct IndexRow {
    /// Keeps what the form does not show, such as the method.
    original: Index,
    name: Field,
    parts: Field,
    is_unique: bool,
}

struct ForeignKeyRow {
    original: Option<Relation>,
    columns: Field,
    table: Field,
    their_columns: Field,
    on_delete: Option<Action>,
}

/// None for an existing table that is still being read.
struct Rows {
    edited: Edited,
    name: Field,
    note: Field,
    schema: String,
    columns: Vec<ColumnRow>,
    /// Positions in `columns`, in key order.
    primary_key: Vec<usize>,
    indexes: Vec<IndexRow>,
    foreign_keys: Vec<ForeignKeyRow>,
}

pub struct TableForm {
    server: Arc<Server>,
    schemas: Vec<String>,
    dialect: Dialect,
    rows: Option<Rows>,
    index_build: IndexBuild,
    planned: Result<Planned>,
    loading: Loading,
}

impl EventEmitter<StructureChanged> for TableForm {}

impl TableForm {
    /// `name` is the schema and name of an existing table.
    pub fn new(
        server: Arc<Server>,
        name: Option<(String, String)>,
        schemas: Vec<String>,
        usual_schema: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut form = Self {
            server,
            schemas,
            dialect: Dialect::Postgres,
            rows: None,
            index_build: IndexBuild::Concurrent,
            planned: Ok(Planned { steps: Vec::new(), warnings: Vec::new() }),
            loading: Loading::Done,
        };
        form.read(name, usual_schema, window, cx);
        form
    }

    fn read(
        &mut self,
        name: Option<(String, String)>,
        usual_schema: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let server = self.server.clone();
        let read = runtime::spawn(cx, async move {
            let dialect = table::dialect(&server).await?;
            let edited = match name {
                Some((schema, name)) => table::read(&server, &schema, &name).await?,
                None => Edited::new(&usual_schema),
            };
            Ok((dialect, edited))
        });
        self.loading = Loading::Reading(cx.spawn_in(window, async move |form, cx| {
            let read = read.await;
            _ = form.update_in(cx, |form, window, cx| {
                form.loading = match read {
                    Ok((dialect, edited)) => {
                        form.dialect = dialect;
                        form.rows = Some(rows_of(edited, window, cx));
                        form.plan(cx);
                        Loading::Done
                    }
                    Err(error) => Loading::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        }));
    }

    fn plan(&mut self, cx: &mut Context<Self>) {
        if let Some(rows) = &self.rows {
            self.planned = plan(&rows.edited(cx), self.dialect, self.index_build);
        }
        cx.notify();
    }

    fn change_rows(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Rows)) {
        if let Some(rows) = &mut self.rows {
            change(rows);
        }
        self.plan(cx);
    }

    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(rows), Ok(planned)) = (&self.rows, &self.planned) else { return };
        let edited = rows.edited(cx);
        let before = edited.before.as_ref().map(|table| table.name.name.clone());
        let after = (rows.schema.clone(), edited.after.name.name.clone());
        let form = cx.weak_entity();
        let steps = planned.steps.clone();
        propose(&self.server, steps, before, window, cx, move |result, window, cx| {
            let has_worked = result.is_ok();
            _ = form.update(cx, |form, cx| {
                // After a failure the form keeps what was typed. MySQL may have done some of the steps, so the
                // list is read again either way.
                if has_worked {
                    form.read(Some(after), String::new(), window, cx);
                }
                cx.emit(StructureChanged);
            });
        });
    }

    // Rendering

    fn render_columns(&self, rows: &Rows, cx: &mut Context<Self>) -> Div {
        let captions = [
            (tr!("Name"), NAME_WIDTH),
            (tr!("Type"), TYPE_WIDTH),
            (tr!("Default"), DEFAULT_WIDTH),
            (tr!("Required"), FLAG_WIDTH),
            (tr!("Key"), FLAG_WIDTH),
            (tr!("Counts up"), FLAG_WIDTH),
        ];
        let captions = captions.map(|(label, width)| heading(label, cx).w(px(width)).flex_shrink_0());
        let captions = h_flex().gap_2().children(captions).child(heading(tr!("Comment"), cx));
        let columns = rows.columns.iter().enumerate().map(|(index, column)| {
            let is_key = rows.primary_key.contains(&index);
            let flag = |name: &'static str, label: String, checked: bool| {
                Checkbox::new((name, index)).accessibility_label(label).checked(checked)
            };
            let cell = |width: f32| div().w(px(width)).flex_shrink_0();
            h_flex()
                .gap_2()
                .child(cell(NAME_WIDTH).child(column.name.input(("column-name", index), tr!("Column name"))))
                .child(cell(TYPE_WIDTH).child(column.data_type.input(("column-type", index), tr!("Type"))))
                .child(
                    cell(DEFAULT_WIDTH)
                        .child(column.default.input(("column-default", index), tr!("Default"))),
                )
                .child(
                    cell(FLAG_WIDTH).child(
                        flag("column-required", tr!("Required"), column.is_required || is_key)
                            .disabled(is_key)
                            .on_click(cx.listener(move |form, checked: &bool, _, cx| {
                                form.change_rows(cx, |rows| rows.columns[index].is_required = *checked);
                            })),
                    ),
                )
                .child(cell(FLAG_WIDTH).child(
                    flag("column-key", tr!("Part of the primary key"), is_key).on_click(cx.listener(
                        move |form, checked: &bool, _, cx| {
                            form.change_rows(cx, |rows| rows.set_key(index, *checked));
                        },
                    )),
                ))
                .child(cell(FLAG_WIDTH).child(
                    flag("column-increments", tr!("Counts up"), column.increments).on_click(cx.listener(
                        move |form, checked: &bool, _, cx| {
                            form.change_rows(cx, |rows| rows.columns[index].increments = *checked);
                        },
                    )),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .child(column.note.input(("column-note", index), tr!("Comment"))),
                )
                .child(remove_button("remove-column", index).on_click(cx.listener(move |form, _, _, cx| {
                    form.change_rows(cx, |rows| rows.remove_column(index));
                })))
        });
        let add = add_button("add-column", tr!("Add column")).on_click(cx.listener(|form, _, window, cx| {
            let row = column_row(None, window, cx);
            row.name.state.update(cx, |name, cx| name.focus(window, cx));
            form.change_rows(cx, |rows| rows.columns.push(row));
        }));
        v_flex().gap_1().child(captions).children(columns).child(h_flex().child(add))
    }

    fn render_indexes(&self, rows: &Rows, cx: &mut Context<Self>) -> Div {
        let indexes = rows.indexes.iter().enumerate().map(|(index, row)| {
            h_flex()
                .gap_2()
                .child(
                    div().w(px(NAME_WIDTH)).child(row.name.input(("index-name", index), tr!("Index name"))),
                )
                .child(
                    div()
                        .flex_1()
                        .child(row.parts.input(("index-columns", index), tr!("Columns of the index"))),
                )
                .child(
                    Checkbox::new(("index-unique", index))
                        .label(tr!("Unique"))
                        .checked(row.is_unique)
                        .on_click(cx.listener(move |form, checked: &bool, _, cx| {
                            form.change_rows(cx, |rows| rows.indexes[index].is_unique = *checked);
                        })),
                )
                .child(remove_button("remove-index", index).on_click(cx.listener(move |form, _, _, cx| {
                    form.change_rows(cx, |rows| drop(rows.indexes.remove(index)));
                })))
        });
        let add = add_button("add-index", tr!("Add index")).on_click(cx.listener(|form, _, window, cx| {
            let row = index_row(Index::default(), window, cx);
            form.change_rows(cx, |rows| rows.indexes.push(row));
        }));
        v_flex().gap_1().child(heading(tr!("Indexes"), cx)).children(indexes).child(h_flex().child(add))
    }

    fn render_foreign_keys(&self, rows: &Rows, cx: &mut Context<Self>) -> Div {
        let foreign_keys = rows.foreign_keys.iter().enumerate().map(|(index, row)| {
            let actions = Action::ALL.map(|action| action.words().to_owned()).to_vec();
            let on_delete = row.on_delete.unwrap_or(Action::NoAction).words();
            let on_delete =
                picker(("on-delete", index), on_delete, actions, cx, move |form, picked, _, cx| {
                    form.change_rows(cx, |rows| {
                        rows.foreign_keys[index].on_delete = Action::of_words(&picked)
                    });
                });
            let muted = |text: String| {
                div().flex_shrink_0().text_sm().text_color(cx.theme().muted_foreground).child(text)
            };
            h_flex()
                .gap_2()
                .child(
                    div()
                        .w(px(NAME_WIDTH))
                        .child(row.columns.input(("key-columns", index), tr!("Columns here"))),
                )
                .child(muted(tr!("points to")))
                .child(div().flex_1().child(row.table.input(("key-table", index), tr!("Table it points to"))))
                .child(
                    div()
                        .w(px(TYPE_WIDTH))
                        .child(row.their_columns.input(("key-their-columns", index), tr!("Columns there"))),
                )
                .child(muted(tr!("on delete")))
                .child(on_delete)
                .child(remove_button("remove-key", index).on_click(cx.listener(move |form, _, _, cx| {
                    form.change_rows(cx, |rows| drop(rows.foreign_keys.remove(index)));
                })))
        });
        let add =
            add_button("add-key", tr!("Add foreign key")).on_click(cx.listener(|form, _, window, cx| {
                let row = foreign_key_row(None, window, cx);
                form.change_rows(cx, |rows| rows.foreign_keys.push(row));
            }));
        v_flex()
            .gap_1()
            .child(heading(tr!("Foreign keys"), cx))
            .children(foreign_keys)
            .child(h_flex().child(add))
    }

    fn render_header(&self, rows: &Rows, cx: &mut Context<Self>) -> Div {
        // Moving a table to another schema is not a change this form can make.
        let schemas = (rows.edited.is_new() && self.server.engine() == Engine::Postgres).then(|| {
            picker("table-schema", rows.schema.clone(), self.schemas.clone(), cx, |form, picked, _, cx| {
                form.change_rows(cx, |rows| rows.schema = picked);
            })
        });
        let can_build_concurrently = self.dialect == Dialect::Postgres && !rows.edited.is_new();
        let index_build = can_build_concurrently.then(|| {
            Checkbox::new("concurrently")
                .label(tr!("Build indexes without blocking writes"))
                .checked(self.index_build == IndexBuild::Concurrent)
                .on_click(cx.listener(|form, checked: &bool, _, cx| {
                    form.index_build = if *checked { IndexBuild::Concurrent } else { IndexBuild::Blocking };
                    form.plan(cx);
                }))
        });
        let has_steps = self.planned.as_ref().is_ok_and(|planned| !planned.steps.is_empty());
        let review = Button::new("review-table")
            .primary()
            .small()
            .label(tr!("Review"))
            .disabled(!has_steps)
            .on_click(cx.listener(|form, _, window, cx| form.review(window, cx)));
        bar(cx)
            .children(schemas)
            .child(rows.name.input("table-name", tr!("Table name")).max_w(px(240.)))
            .child(rows.note.input("table-note", tr!("Comment on the table")).max_w(px(320.)))
            .child(div().flex_1())
            .children(index_build)
            .child(review)
    }

    fn render_plan(&self, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let content = match &self.planned {
            Err(error) => {
                return div()
                    .p_3()
                    .child(error_text("plan-error", format!("{error:#}"), cx))
                    .into_any_element();
            }
            Ok(planned) if planned.steps.is_empty() => {
                return div()
                    .p_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr!("Nothing to change"))
                    .into_any_element();
            }
            Ok(planned) => {
                let warnings = planned
                    .warnings
                    .iter()
                    .map(|warning| div().text_sm().text_color(theme.warning).child(warning.clone()));
                v_flex().gap_3().children(warnings).child(render_steps(&planned.steps, cx))
            }
        };
        div().id("table-sql").size_full().overflow_y_scroll().p_3().child(content).into_any_element()
    }
}

impl Render for TableForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(loading) = self.loading.render(cx) {
            return loading;
        }
        let Some(rows) = &self.rows else { return div().into_any_element() };
        let fields = v_flex()
            .id("table-fields")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .gap_4()
            .child(self.render_columns(rows, cx))
            .child(self.render_indexes(rows, cx))
            .child(self.render_foreign_keys(rows, cx));
        let split = v_resizable("table-split").child(resizable_panel().child(fields)).child(
            resizable_panel()
                .size(px(220.))
                .size_range(px(80.)..px(600.))
                .child(div().size_full().bg(crate::theme::well()).child(self.render_plan(cx))),
        );
        v_flex()
            .size_full()
            .child(self.render_header(rows, cx))
            .child(div().flex_1().min_h_0().child(split))
            .into_any_element()
    }
}

fn add_button(id: &'static str, label: String) -> Button {
    Button::new(id).ghost().small().icon(IconName::Plus).label(label)
}

fn remove_button(id: &'static str, index: usize) -> Button {
    Button::new((id, index)).ghost().small().icon(IconName::X).tooltip(tr!("Remove"))
}

// Between the fields and the table they mean

fn rows_of(edited: Edited, window: &mut Window, cx: &mut Context<TableForm>) -> Rows {
    let table = &edited.after;
    let schema = if table.name.schema.is_empty() { "public".to_owned() } else { table.name.schema.clone() };
    let position = |name: &String| table.columns.iter().position(|column| column.name == *name);
    let primary_key = table.primary_key.iter().filter_map(position).collect();
    let is_new = edited.is_new();
    let columns = table.columns.iter().map(|column| {
        let mut row = column_row(Some(column), window, cx);
        if is_new {
            row.original = None;
        }
        row
    });
    let columns = columns.collect();
    let indexes = table.indexes.iter().map(|index| index_row(index.clone(), window, cx)).collect();
    let relations = edited.after_relations.iter();
    let foreign_keys = relations.map(|relation| foreign_key_row(Some(relation), window, cx)).collect();
    Rows {
        name: Field::new(&table.name.name, tr!("Table name"), window, cx),
        note: Field::new(table.note.as_deref().unwrap_or_default(), tr!("Comment"), window, cx),
        schema,
        columns,
        primary_key,
        indexes,
        foreign_keys,
        edited,
    }
}

fn column_row(column: Option<&Column>, window: &mut Window, cx: &mut Context<TableForm>) -> ColumnRow {
    let shown = column.cloned().unwrap_or_default();
    let default = shown.default.as_ref().map(text_of_default).unwrap_or_default();
    ColumnRow {
        name: Field::new(&shown.name, tr!("Name"), window, cx),
        data_type: Field::new(&shown.data_type, tr!("Type"), window, cx),
        default: Field::new(&default, "", window, cx),
        note: Field::new(shown.note.as_deref().unwrap_or_default(), "", window, cx),
        is_required: shown.is_required,
        increments: shown.increments,
        original: column.cloned(),
    }
}

fn index_row(index: Index, window: &mut Window, cx: &mut Context<TableForm>) -> IndexRow {
    IndexRow {
        name: Field::new(index.name.as_deref().unwrap_or_default(), tr!("Name, optional"), window, cx),
        parts: Field::new(&text_of_index_parts(&index.parts), tr!("city, created_at desc"), window, cx),
        is_unique: index.is_unique,
        original: index,
    }
}

fn foreign_key_row(
    relation: Option<&Relation>,
    window: &mut Window,
    cx: &mut Context<TableForm>,
) -> ForeignKeyRow {
    let columns = |end: Option<&End>| end.map(|end| end.columns.join(", ")).unwrap_or_default();
    let table = relation.map(|relation| relation.to.table.to_string()).unwrap_or_default();
    ForeignKeyRow {
        columns: Field::new(&columns(relation.map(|relation| &relation.from)), "customer_id", window, cx),
        table: Field::new(&table, "customers", window, cx),
        their_columns: Field::new(&columns(relation.map(|relation| &relation.to)), "id", window, cx),
        on_delete: relation.and_then(|relation| relation.on_delete),
        original: relation.cloned(),
    }
}

fn some_text(field: &Field, cx: &App) -> Option<String> {
    Some(field.text(cx)).filter(|text| !text.is_empty())
}

impl Rows {
    fn set_key(&mut self, column: usize, is_key: bool) {
        self.primary_key.retain(|position| *position != column);
        if is_key {
            self.primary_key.push(column);
        }
    }

    fn remove_column(&mut self, column: usize) {
        self.columns.remove(column);
        self.primary_key.retain(|position| *position != column);
        for position in &mut self.primary_key {
            if *position > column {
                *position -= 1;
            }
        }
    }

    /// The new names of columns that an index or a foreign key still calls by the old one.
    fn renamed(&self, columns: &[Column]) -> Vec<(String, String)> {
        let renamed = self.columns.iter().zip(columns).filter_map(|(row, column)| {
            let old = &row.original.as_ref()?.name;
            let is_gone = columns.iter().all(|column| column.name != *old);
            is_gone.then(|| (old.clone(), column.name.clone()))
        });
        renamed.collect()
    }

    fn edited(&self, cx: &App) -> Edited {
        let columns: Vec<Column> = self.columns.iter().map(|row| row.column(cx)).collect();
        let renamed = self.renamed(&columns);
        let new_name = |name: String| {
            let found = renamed.iter().find(|(old, _)| *old == name);
            found.map_or(name.clone(), |(_, new)| new.clone())
        };
        let mut edited = self.edited.clone();
        let table = &mut edited.after;
        let name = self.name.text(cx);
        table.name = if edited.before.is_some() {
            Name { name, ..table.name.clone() }
        } else {
            Name::new(&self.schema, &name)
        };
        table.note = some_text(&self.note, cx);
        table.primary_key = self.primary_key.iter().map(|position| columns[*position].name.clone()).collect();
        table.columns = columns;
        for position in &self.primary_key {
            table.columns[*position].is_required = true;
        }
        table.indexes = self.indexes.iter().map(|row| row.index(&new_name, cx)).collect();
        let from = table.name.clone();
        edited.after_relations =
            self.foreign_keys.iter().map(|row| row.relation(&from, &new_name, cx)).collect();
        edited.original_names =
            self.columns.iter().map(|row| Some(row.original.as_ref()?.name.clone())).collect();
        edited
    }
}

impl ColumnRow {
    fn column(&self, cx: &App) -> Column {
        let shown_default = self.default.text(cx);
        let original_default = self.original.as_ref().and_then(|column| column.default.clone());
        // What was not touched stays exactly as the server gave it.
        let is_same = original_default.as_ref().map(text_of_default).unwrap_or_default() == shown_default;
        Column {
            name: self.name.text(cx),
            data_type: self.data_type.text(cx),
            is_required: self.is_required,
            increments: self.increments,
            default: if is_same { original_default } else { default_of_text(&shown_default) },
            note: some_text(&self.note, cx),
        }
    }
}

impl IndexRow {
    fn index(&self, new_name: impl Fn(String) -> String, cx: &App) -> Index {
        let parts = index_parts_of_text(&self.parts.text(cx)).into_iter().map(|part| match part.value {
            IndexValue::Column(name) => IndexPart { value: IndexValue::Column(new_name(name)), ..part },
            IndexValue::Expression(_) => part,
        });
        Index {
            name: some_text(&self.name, cx),
            parts: parts.collect(),
            is_unique: self.is_unique,
            ..self.original.clone()
        }
    }
}

impl ForeignKeyRow {
    fn relation(&self, from: &Name, new_name: impl Fn(String) -> String, cx: &App) -> Relation {
        let their_table = self.table.text(cx);
        let to = match their_table.split_once('.') {
            Some((schema, name)) => Name::new(schema, name),
            None => Name::plain(&their_table),
        };
        let columns = names_of_text(&self.columns.text(cx)).into_iter().map(new_name).collect();
        let usual = Relation {
            name: None,
            from: End { table: from.clone(), columns: Vec::new(), is_optional: false },
            to: End { table: to.clone(), columns: Vec::new(), is_optional: false },
            kind: RelationKind::ManyToOne,
            on_delete: None,
            on_update: None,
            color: None,
            note: None,
            is_inactive: false,
        };
        let original = self.original.clone().unwrap_or(usual);
        Relation {
            from: End { table: from.clone(), columns, ..original.from },
            to: End { table: to, columns: names_of_text(&self.their_columns.text(cx)), ..original.to },
            on_delete: self.on_delete,
            ..original
        }
    }
}
