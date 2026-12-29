//! The table that rows go into, and which column of theirs goes where.

use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    *,
};

use super::super::{
    admin::{heading, picker, text_field, text_of},
    parts::error_text,
};
use crate::{
    db::{Engine, Relation, RelationKind, Server},
    runtime,
    transfer::load::{Target, TargetColumn},
};

const LEFT_OUT: &str = phrase!("Leave out");
const COLUMN_WIDTH: f32 = 200.;

/// A column that arrives.
#[derive(Clone, Debug)]
pub struct Arriving {
    pub name: String,
    /// The type it gets in a new table.
    pub data_type: String,
    pub example: String,
}

struct Row {
    arriving: Arriving,
    is_chosen: bool,
    /// For a new table.
    new_name: Entity<InputState>,
    new_type: Entity<InputState>,
    /// The column of an existing table.
    existing: Option<TargetColumn>,
    _typing: [Subscription; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Into {
    New,
    Existing,
}

/// Whether a column can stay behind. A table that is copied whole cannot leave one out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    Allowed,
    NotPossible,
}

pub struct Destination {
    server: Arc<Server>,
    leaving: Leaving,
    into: Into,
    tables: Vec<Relation>,
    schema: String,
    name: Entity<InputState>,
    chosen_table: Option<Relation>,
    columns: Vec<TargetColumn>,
    rows: Vec<Row>,
    error: Option<String>,
    reading: Task<()>,
    _typing: Subscription,
}

impl Destination {
    pub fn new(
        server: Arc<Server>,
        suggested_name: &str,
        arriving: Vec<Arriving>,
        leaving: Leaving,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (name, typing) =
            text_field(suggested_name, tr!("Table name"), window, cx, |_: &mut Self, cx| cx.notify());
        let rows = arriving.into_iter().map(|arriving| {
            let (new_name, naming) =
                text_field(&arriving.name, tr!("Column name"), window, cx, |_: &mut Self, cx| cx.notify());
            let (new_type, typing) =
                text_field(&arriving.data_type, tr!("Type"), window, cx, |_: &mut Self, cx| cx.notify());
            Row { arriving, is_chosen: true, new_name, new_type, existing: None, _typing: [naming, typing] }
        });
        let rows = rows.collect();
        let mut destination = Self {
            server,
            leaving,
            into: Into::New,
            tables: Vec::new(),
            schema: String::new(),
            name,
            chosen_table: None,
            columns: Vec::new(),
            rows,
            error: None,
            reading: Task::ready(()),
            _typing: typing,
        };
        destination.read_tables(cx);
        destination
    }

    fn read_tables(&mut self, cx: &mut Context<Self>) {
        let server = self.server.clone();
        let read = runtime::spawn(cx, async move {
            let relations = server.relations().await?;
            Ok((server.current_database().await?, relations))
        });
        self.reading = cx.spawn(async move |destination, cx| {
            let read = read.await;
            _ = destination.update(cx, |destination, cx| {
                match read {
                    Ok((database, relations)) => {
                        let is_postgres = destination.server.engine() == Engine::Postgres;
                        destination.schema = if is_postgres { "public".into() } else { database };
                        let is_table = |relation: &Relation| relation.kind == RelationKind::Table;
                        destination.tables = relations.into_iter().filter(is_table).collect();
                    }
                    Err(error) => destination.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        });
    }

    fn choose_table(&mut self, label: &str, cx: &mut Context<Self>) {
        let Some(table) = self.tables.iter().find(|table| label_of(table) == label).cloned() else { return };
        self.chosen_table = Some(table.clone());
        self.columns.clear();
        self.error = None;
        let server = self.server.clone();
        let read = runtime::spawn(cx, async move { server.open_table(table).await });
        self.reading = cx.spawn(async move |destination, cx| {
            let read = read.await;
            _ = destination.update(cx, |destination, cx| {
                match read {
                    Ok(table) => {
                        let columns = table.columns.into_iter();
                        let columns =
                            columns.map(|one| TargetColumn { name: one.name, data_type: one.data_type });
                        destination.columns = columns.collect();
                        destination.match_names();
                    }
                    Err(error) => destination.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn match_names(&mut self) {
        for row in &mut self.rows {
            let is_same = |column: &&TargetColumn| column.name.eq_ignore_ascii_case(&row.arriving.name);
            row.existing = self.columns.iter().find(is_same).cloned();
        }
    }

    /// Which of the arriving columns are taken, and the table they go into.
    pub fn target(&self, cx: &App) -> Result<(Vec<usize>, Target)> {
        let is_new = self.into == Into::New;
        let (schema, table) = if is_new {
            (self.schema.clone(), text_of(&self.name, cx))
        } else {
            let table = self.chosen_table.as_ref().context(said!("Choose a table"))?;
            (table.schema.clone(), table.name.clone())
        };
        let mut chosen = Vec::new();
        let mut columns: Vec<TargetColumn> = Vec::new();
        for (index, row) in self.rows.iter().enumerate() {
            let column = if is_new {
                let column =
                    TargetColumn { name: text_of(&row.new_name, cx), data_type: text_of(&row.new_type, cx) };
                row.is_chosen.then_some(column)
            } else {
                row.existing.clone()
            };
            let Some(column) = column else {
                let may_leave = self.leaving == Leaving::Allowed;
                ensure!(
                    may_leave,
                    said!(
                        "%{arriving} has no place. Copy a query without it instead",
                        arriving = row.arriving.name
                    )
                );
                continue;
            };
            ensure!(!column.name.is_empty(), said!("%{arriving} needs a name", arriving = row.arriving.name));
            ensure!(!column.data_type.is_empty(), said!("%{column} needs a type", column = column.name));
            let is_twice = columns.iter().any(|earlier| earlier.name == column.name);
            ensure!(!is_twice, said!("Two columns go into %{column}", column = column.name));
            chosen.push(index);
            columns.push(column);
        }
        let target = Target { schema, table, columns, is_new };
        target.statements(self.server.engine())?;
        Ok((chosen, target))
    }

    // Rendering

    fn render_table(&self, cx: &mut Context<Self>) -> Div {
        let kinds =
            [(Into::New, tr!("New table")), (Into::Existing, tr!("Existing table"))].map(|(into, label)| {
                Button::new(label.clone()).label(label).selected(self.into == into).on_click(cx.listener(
                    move |destination, _, _, cx| {
                        destination.into = into;
                        cx.notify();
                    },
                ))
            });
        let mut schemas: Vec<String> = self.tables.iter().map(|table| table.schema.clone()).collect();
        schemas.push(self.schema.clone());
        schemas.sort();
        schemas.dedup();
        let table = match self.into {
            Into::New => {
                let has_schemas = self.server.engine() == Engine::Postgres;
                let schema = has_schemas.then(|| {
                    picker("into-schema", self.schema.clone(), schemas, cx, |destination, picked, _, cx| {
                        destination.schema = picked;
                        cx.notify();
                    })
                });
                let name = Input::new(&self.name).id("into-name").aria_label(tr!("Table name")).small();
                h_flex().gap_2().children(schema).child(name.w(px(240.)))
            }
            Into::Existing => {
                let chosen = self.chosen_table.as_ref().map_or_else(|| tr!("Choose a table"), label_of);
                let tables = self.tables.iter().map(label_of).collect();
                h_flex().child(picker("into-table", chosen, tables, cx, |destination, picked, _, cx| {
                    destination.choose_table(&picked, cx);
                }))
            }
        };
        h_flex().gap_2().child(ButtonGroup::new("into").outline().small().children(kinds)).child(table)
    }

    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let place = match self.into {
            Into::New => {
                let check = (self.leaving == Leaving::Allowed).then(|| {
                    Checkbox::new(("take-column", index))
                        .accessibility_label(tr!("Take %{arriving}", arriving = row.arriving.name))
                        .checked(row.is_chosen)
                        .on_click(cx.listener(move |destination, checked: &bool, _, cx| {
                            destination.rows[index].is_chosen = *checked;
                            cx.notify();
                        }))
                });
                let name = Input::new(&row.new_name).id(("new-column", index)).aria_label(tr!("Column name"));
                let data_type = Input::new(&row.new_type).id(("new-type", index)).aria_label(tr!("Type"));
                h_flex()
                    .gap_2()
                    .children(check)
                    .child(name.small().w(px(COLUMN_WIDTH)))
                    .child(data_type.small().w(px(160.)))
            }
            Into::Existing => {
                let mut options = vec![tr!(LEFT_OUT)];
                options.extend(self.columns.iter().map(|column| column.name.clone()));
                let chosen =
                    row.existing.as_ref().map_or_else(|| tr!(LEFT_OUT), |column| column.name.clone());
                let data_type = row.existing.as_ref().map(|column| column.data_type.clone());
                let place =
                    picker(("column", index), chosen, options, cx, move |destination, picked, _, cx| {
                        let found = destination.columns.iter().find(|column| column.name == picked).cloned();
                        destination.rows[index].existing = found;
                        cx.notify();
                    });
                h_flex()
                    .gap_2()
                    .child(place)
                    .children(data_type.map(|text| div().text_color(muted).child(text)))
            }
        };
        h_flex()
            .gap_3()
            .text_sm()
            .child(div().w(px(COLUMN_WIDTH)).flex_shrink_0().truncate().child(row.arriving.name.clone()))
            .child(place)
            .child(div().flex_1().min_w_0().truncate().text_color(muted).child(row.arriving.example.clone()))
    }
}

impl Render for Destination {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> =
            self.rows.iter().enumerate().map(|(index, row)| self.render_row(index, row, cx)).collect();
        v_flex()
            .gap_3()
            .child(self.render_table(cx))
            .children(self.error.clone().map(|error| error_text("destination-error", error, cx)))
            .child(v_flex().gap_1().child(heading(tr!("Columns"), cx)).children(rows))
    }
}

fn label_of(table: &Relation) -> String {
    if table.schema.is_empty() { table.name.clone() } else { format!("{}.{}", table.schema, table.name) }
}
