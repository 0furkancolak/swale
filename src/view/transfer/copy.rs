//! A table or the rows of a query into another connection, also one of another engine.

use std::sync::Arc;

use anyhow::Result;
use gpui_kit::{
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonGroup, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState},
        spinner::Spinner,
        v_flex,
    },
    *,
};

use super::{
    super::{
        admin::{heading, picker},
        approval,
        parts::error_text,
    },
    destination::{Arriving, Destination, Leaving},
    moving::{Input, Moving},
};
use crate::{
    connections::Connection,
    db::{Relation, RelationKind, Server},
    guard::Place,
    runtime,
    transfer::copy::{Source, SourceColumn, target_columns},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum From {
    Table,
    Query,
}

enum State {
    Choosing,
    Preparing { _task: Task<()> },
    Ready { source: Source, target: Arc<Server>, destination: Entity<Destination>, _changes: Subscription },
}

pub struct CopyView {
    server: Arc<Server>,
    connections: Vec<Connection>,
    from: From,
    tables: Vec<Relation>,
    table: Option<Relation>,
    query: Entity<EditorState>,
    connection: Option<Connection>,
    state: State,
    error: Option<String>,
    moving: Entity<Moving>,
    _reading: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl CopyView {
    pub fn new(
        server: Arc<Server>,
        connections: Vec<Connection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .folding(false)
                .indent_guides(false)
                .placeholder("select * from orders where created_at > '2026-01-01'")
        });
        let typing = cx.observe(&query, |_, _, cx| cx.notify());
        let moving = cx.new(Moving::new);
        let changes = cx.observe(&moving, |_, _, cx| cx.notify());
        let asked = server.clone();
        let read = runtime::spawn(cx, async move { asked.relations().await });
        let reading = cx.spawn(async move |view, cx| {
            let read = read.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                match read {
                    Ok(relations) => {
                        let has_rows = |relation: &Relation| relation.kind != RelationKind::Keys;
                        view.tables = relations.into_iter().filter(has_rows).collect();
                    }
                    Err(error) => view.error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        });
        Self {
            server,
            connections,
            from: From::Table,
            tables: Vec::new(),
            table: None,
            query,
            connection: None,
            state: State::Choosing,
            error: None,
            moving,
            _reading: reading,
            _subscriptions: [typing, changes],
        }
    }

    fn source(&self, cx: &App) -> Option<Source> {
        match self.from {
            From::Table => {
                let table = self.table.as_ref()?;
                Some(Source::Table { schema: table.schema.clone(), name: table.name.clone() })
            }
            From::Query => {
                let text = self.query.read(cx).value().trim().to_owned();
                (!text.is_empty()).then_some(Source::Query(text))
            }
        }
    }

    /// Opens the other connection and asks both sides what they need for the form.
    fn prepare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(source), Some(connection)) = (self.source(cx), self.connection.clone()) else { return };
        self.error = None;
        let (server, wanted) = (self.server.clone(), source.clone());
        let other = connection.clone();
        let prepared = runtime::spawn(cx, async move {
            let columns = wanted.columns(&server).await?;
            let target = other.open("").await?;
            let database = target.current_database().await?;
            Ok((columns, target, database))
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let prepared = prepared.await;
            _ = view.update_in(cx, |view, window, cx| {
                match prepared {
                    Ok((columns, target, database)) => {
                        // Locked until the person unlocks it in the review, whatever the first connection is.
                        approval::opened(&target, Place::new(connection, database), cx);
                        view.show(source, columns, target, window, cx);
                    }
                    Err(error) => {
                        view.error = Some(format!("{error:#}"));
                        view.state = State::Choosing;
                    }
                }
                cx.notify();
            });
        });
        self.state = State::Preparing { _task: task };
        cx.notify();
    }

    fn show(
        &mut self,
        source: Source,
        columns: Vec<SourceColumn>,
        target: Arc<Server>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let types = target_columns(self.server.engine(), target.engine(), &columns);
        let arriving = types.into_iter().zip(columns).map(|(column, source)| Arriving {
            name: column.name,
            data_type: column.data_type,
            example: source.data_type,
        });
        let arriving = arriving.collect();
        let name = match &source {
            Source::Table { name, .. } => name.clone(),
            Source::Query(_) => String::new(),
        };
        let into = target.clone();
        let destination =
            cx.new(|cx| Destination::new(into, &name, arriving, Leaving::NotPossible, window, cx));
        let changes = cx.observe(&destination, |_, _, cx| cx.notify());
        self.state = State::Ready { source, target, destination, _changes: changes };
    }

    fn review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Ready { source, target: server, destination, .. } = &self.state else { return };
        let Ok((_, target)) = destination.read(cx).target(cx) else { return };
        let (server, input) = (server.clone(), Input::Rows(self.server.clone(), source.clone()));
        self.moving.update(cx, |moving, cx| moving.propose(&server, target, input, window, cx));
    }

    /// What was prepared belongs to the old choice.
    fn choose_again(&mut self, cx: &mut Context<Self>) {
        self.state = State::Choosing;
        self.error = None;
        cx.notify();
    }

    fn render_source(&self, cx: &mut Context<Self>) -> Div {
        let kinds = [(From::Table, "Table"), (From::Query, "Query")].map(|(from, label)| {
            Button::new(label).label(label).selected(self.from == from).on_click(cx.listener(
                move |view, _, _, cx| {
                    view.from = from;
                    view.choose_again(cx);
                },
            ))
        });
        let label = |table: &Relation| format!("{}.{}", table.schema, table.name);
        let table = (self.from == From::Table).then(|| {
            let chosen = self.table.as_ref().map_or("Choose a table".to_owned(), label);
            let tables = self.tables.iter().map(label).collect();
            picker("from-table", chosen, tables, cx, move |view, picked, _, cx| {
                view.table = view.tables.iter().find(|table| label(table) == picked).cloned();
                view.choose_again(cx);
            })
        });
        let query = (self.from == From::Query)
            .then(|| div().h(px(120.)).w_full().child(Editor::new(&self.query).small().size_full()));
        v_flex()
            .gap_2()
            .child(heading("From", cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(ButtonGroup::new("from").outline().small().children(kinds))
                    .children(table),
            )
            .children(query)
    }

    fn render_target(&self, cx: &mut Context<Self>) -> Div {
        let chosen = self.connection.as_ref().map_or("Choose a connection", |connection| &connection.name);
        let names = self.connections.iter().map(|connection| connection.name.clone()).collect();
        let connection = picker("into-connection", chosen.to_owned(), names, cx, |view, picked, _, cx| {
            let found = view.connections.iter().find(|connection| connection.name == picked);
            view.connection = found.cloned();
            view.choose_again(cx);
        });
        let is_ready = self.connection.is_some() && self.source(cx).is_some();
        let next: AnyElement = match &self.state {
            State::Choosing => Button::new("prepare-copy")
                .outline()
                .small()
                .label("Connect")
                .disabled(!is_ready)
                .on_click(cx.listener(|view, _, window, cx| view.prepare(window, cx)))
                .into_any_element(),
            State::Preparing { .. } => Spinner::new().small().into_any_element(),
            State::Ready { .. } => div().into_any_element(),
        };
        v_flex().gap_2().child(heading("Into", cx)).child(h_flex().gap_2().child(connection).child(next))
    }

    fn render_destination(&self, destination: &Entity<Destination>, cx: &mut Context<Self>) -> Div {
        let target: Result<_> = destination.read(cx).target(cx);
        let review = Button::new("review-copy")
            .primary()
            .small()
            .label("Review")
            .disabled(target.is_err())
            .on_click(cx.listener(|view, _, window, cx| view.review(window, cx)));
        let error = target.err().map(|error| error_text("copy-target-error", format!("{error:#}"), cx));
        v_flex().gap_3().child(destination.clone()).children(error).child(h_flex().child(review))
    }
}

impl Render for CopyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.moving.read(cx).is_idle() {
            return self.moving.clone().into_any_element();
        }
        let destination = match &self.state {
            State::Ready { destination, .. } => Some(self.render_destination(destination, cx)),
            State::Choosing | State::Preparing { .. } => None,
        };
        v_flex()
            .id("copy")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .gap_4()
            .child(self.render_source(cx))
            .child(self.render_target(cx))
            .children(self.error.clone().map(|error| error_text("copy-error", error, cx)))
            .children(destination)
            .into_any_element()
    }
}
