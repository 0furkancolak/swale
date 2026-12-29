//! How a table, a view or a function is defined.

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    browser::ConnectionLost,
    format::{format_bytes, group_thousands},
    keys::ReloadPage,
    parts::{bar, message, retry_button, sql},
    sidebar::{object_label, relation_label},
};
use crate::{
    db::{
        Relation, Server,
        details::{
            self, ColumnDetails, Definition, Fact, IndexDetails, Object, Partition, Quantity, Structure,
        },
        words::Words,
    },
    runtime, theme,
};

#[derive(Clone)]
pub enum Subject {
    Relation(Relation),
    Object(Object),
}

impl Subject {
    fn name(&self) -> &str {
        match self {
            Self::Relation(relation) => &relation.name,
            Self::Object(object) => &object.name,
        }
    }

    /// Such as "public view".
    fn place(&self) -> String {
        let (schema, kind) = match self {
            Self::Relation(relation) => (&relation.schema, relation_label(relation.kind)),
            Self::Object(object) => (&object.schema, object_label(object.kind)),
        };
        format!("{schema} {kind}").trim_start().to_owned()
    }

    pub async fn describe(&self, server: &Server) -> anyhow::Result<Structure> {
        match self {
            Self::Relation(relation) => details::describe_relation(server, relation).await,
            Self::Object(object) => details::describe_object(server, object).await,
        }
    }
}

enum State {
    Reading { _task: Task<()> },
    Read(Structure),
    Failed(String),
}

pub struct StructureView {
    server: Arc<Server>,
    subject: Subject,
    state: State,
    /// Drawn after the name.
    header_slot: Option<HeaderSlot>,
}

pub type HeaderSlot = std::rc::Rc<dyn Fn(&mut App) -> AnyElement>;

impl EventEmitter<ConnectionLost> for StructureView {}

impl StructureView {
    pub fn new(
        server: Arc<Server>,
        subject: Subject,
        header_slot: Option<HeaderSlot>,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = Self::read(&server, &subject, cx);
        Self { server, subject, state, header_slot }
    }

    fn read(server: &Arc<Server>, subject: &Subject, cx: &mut Context<Self>) -> State {
        let (server, subject) = (server.clone(), subject.clone());
        let structure = runtime::spawn(cx, async move { subject.describe(&server).await });
        let task = cx.spawn(async move |view, cx| {
            let structure = structure.await;
            _ = view.update(cx, |view: &mut Self, cx| {
                view.state = match structure {
                    Ok(structure) => State::Read(structure),
                    Err(error) => State::Failed(format!("{error:#}")),
                };
                cx.notify();
            });
        });
        State::Reading { _task: task }
    }

    pub fn read_again(&mut self, cx: &mut Context<Self>) {
        if self.server.is_closed() {
            cx.emit(ConnectionLost);
        } else {
            self.state = Self::read(&self.server, &self.subject, cx);
            cx.notify();
        }
    }
}

impl Render for StructureView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let slot = self.header_slot.clone().map(|draw| draw(cx));
        let reload = Button::new("reload-structure")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .tooltip_with_action(tr!("Reload"), &ReloadPage, None)
            .loading(matches!(self.state, State::Reading { .. }))
            .on_click(cx.listener(|view, _, _, cx| view.read_again(cx)));
        // The tab names a table already.
        let name = slot.is_none().then(|| {
            let place = div().flex_shrink_0().text_color(cx.theme().muted_foreground);
            h_flex()
                .min_w_0()
                .gap_2()
                .child(div().truncate().font_medium().child(self.subject.name().to_owned()))
                .child(place.child(self.subject.place()))
        });
        let header = bar(cx).children(slot).children(name).child(div().flex_1()).child(reload);
        let content = match &self.state {
            State::Reading { .. } => {
                h_flex().size_full().justify_center().child(Spinner::new()).into_any_element()
            }
            State::Read(structure) => {
                render_structure(structure, self.server.engine().columns_are_called(), cx).into_any_element()
            }
            State::Failed(error) => {
                let retry = cx.listener(|view, _: &ClickEvent, _, cx| view.read_again(cx));
                message(tr!("%{subject} could not be read", subject = self.subject.name()), error.clone(), cx)
                    .child(retry_button(retry))
                    .into_any_element()
            }
        };
        v_flex().size_full().child(header).child(div().flex_1().min_h_0().bg(theme::well()).child(content))
    }
}

/// shortcut: every line is drawn each frame, upgrade to a virtual list when tables with thousands of columns
/// scroll slowly.
fn render_structure(structure: &Structure, columns_are_called: Words, cx: &App) -> impl IntoElement + use<> {
    let columns = structure.columns.iter().map(|column| render_column(column, cx)).collect();
    let indexes = structure.indexes.iter().map(|index| render_index(index, cx)).collect();
    let definitions = |list: &[Definition]| list.iter().map(|one| render_definition(one, cx)).collect();
    let columns_title = if columns_are_called.one == "field" { tr!("Fields") } else { tr!("Columns") };
    let partitions = structure.partitions.iter().map(|partition| render_partition(partition, cx)).collect();
    let sections = v_flex()
        .children(render_facts(&structure.facts, cx))
        .children(section(columns_title, columns, cx))
        .children(section(tr!("Indexes"), indexes, cx))
        .children(section(tr!("Partitions"), partitions, cx))
        .children(section(tr!("Constraints"), definitions(&structure.constraints), cx))
        .children(section(tr!("Foreign keys"), definitions(&structure.references), cx))
        .children(section(tr!("Referenced by"), definitions(&structure.referenced_by), cx))
        .children(section(tr!("Triggers"), definitions(&structure.triggers), cx))
        .children((!structure.statement.is_empty()).then(|| render_statement(&structure.statement, cx)));
    div().size_full().overflow_y_scrollbar().child(sections)
}

/// None without any lines.
fn section(title: String, lines: Vec<Div>, cx: &App) -> Option<Div> {
    if lines.is_empty() {
        return None;
    }
    let count = div().text_color(cx.theme().muted_foreground).child(lines.len().to_string());
    let heading = heading(title, cx).child(count);
    Some(v_flex().child(heading).children(lines).pb_2())
}

fn heading(title: String, cx: &App) -> Div {
    h_flex()
        .h_8()
        .px_3()
        .gap_2()
        .text_xs()
        .text_color(cx.theme().foreground)
        .child(div().font_medium().child(title))
}

/// A line that lights up under the pointer, so a value is easy to follow back to its name.
fn line(cx: &App) -> Div {
    let hover = cx.theme().table_hover;
    h_flex()
        .items_start()
        .px_3()
        .py_1()
        .gap_3()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .hover(move |this| this.bg(hover))
}

fn render_column(column: &ColumnDetails, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let key = div()
        .flex_shrink_0()
        .w_4()
        .pt(px(2.))
        .when(column.is_in_key, |this| this.child(Icon::new(IconName::Key).xsmall().text_color(muted)));
    let required = if column.is_nullable { String::new() } else { tr!("not null") };
    line(cx)
        .child(key)
        .child(div().w(px(200.)).flex_shrink_0().child(column.name.clone()))
        .child(div().w(px(200.)).flex_shrink_0().text_color(cx.theme().link).child(column.data_type.clone()))
        .child(div().w(px(64.)).flex_shrink_0().text_color(muted).child(required))
        .child(div().flex_1().min_w_0().child(sql(column.default.clone().into(), cx)))
        .child(div().flex_1().min_w_0().text_color(muted).child(column.comment.clone()))
}

/// None for an engine that has nothing to say about the table as a whole.
fn render_facts(facts: &[Fact], cx: &App) -> Option<Div> {
    if facts.is_empty() {
        return None;
    }
    let lines = facts.iter().map(|fact| {
        let value = match &fact.value {
            Quantity::Text(text) => text.clone(),
            Quantity::Count(count) => group_thousands(*count),
            Quantity::Bytes(bytes) => format_bytes(*bytes),
        };
        line(cx)
            .child(
                div()
                    .w(px(228.))
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground)
                    .child(fact.name.clone()),
            )
            .child(div().flex_1().min_w_0().child(value))
    });
    Some(v_flex().pt_2().children(lines).pb_2())
}

fn render_partition(partition: &Partition, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let counted = |count, words: Words| format!("{} {}", group_thousands(count), words.for_count(count));
    let number = |text: String| div().w(px(120.)).flex_shrink_0().text_color(muted).child(text);
    line(cx)
        .child(div().w(px(228.)).flex_shrink_0().child(partition.name.clone()))
        .child(number(counted(partition.rows, Words::ROWS)))
        .child(number(counted(partition.parts, Words { one: phrase!("part"), many: phrase!("parts") })))
        .child(number(format_bytes(partition.bytes)))
}

fn render_index(index: &IndexDetails, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let uses = match index.uses {
        Some(0) => tr!("never used"),
        Some(1) => tr!("used once"),
        Some(uses) => tr!("used %{uses} times", uses),
        None => String::new(),
    };
    let size = index.bytes.map(format_bytes).unwrap_or_default();
    let facts = h_flex().flex_shrink_0().gap_3().text_color(muted).child(size).child(uses);
    render_named(&index.name, &index.definition, cx).child(facts)
}

fn render_definition(definition: &Definition, cx: &App) -> Div {
    render_named(&definition.name, &definition.text, cx)
}

fn render_named(name: &str, text: &str, cx: &App) -> Div {
    line(cx)
        .child(div().w(px(228.)).flex_shrink_0().child(name.to_owned()))
        .child(div().flex_1().min_w_0().child(sql(text.to_owned().into(), cx)))
}

fn render_statement(statement: &str, cx: &App) -> Div {
    let statement = SharedString::from(statement.trim_end().to_owned());
    let copied = statement.to_string();
    let copy = Button::new("copy-ddl")
        .ghost()
        .small()
        .icon(IconName::Copy)
        .tooltip(tr!("Copy DDL"))
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())));
    let text = div()
        .px_3()
        .pb_3()
        .text_xs()
        .font_family(cx.theme().mono_font_family.clone())
        .child(sql(statement, cx));
    v_flex().child(heading("DDL".to_owned(), cx).justify_between().pr_2().child(copy)).child(text)
}
