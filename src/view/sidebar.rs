//! What the tree on the left shows: databases, schemas and what is in them, narrowed by what was typed.

use std::collections::{BTreeSet, HashMap};

use gpui_kit::{
    App, ClickEvent, Hsla, Pixels, SharedString, Styled as _, Window,
    assets::IconName,
    base::{TreeEntry, TreeItem},
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, label::Label, list::ListItem,
        spinner::Spinner,
    },
    div,
    prelude::{
        FluentBuilder as _, InteractiveElement as _, IntoElement as _, ParentElement as _,
        StatefulInteractiveElement as _,
    },
    px,
};

use super::databases::{ColumnList, Contents, Database, ObjectList, Progress};
use crate::{
    db::{
        Relation, RelationKind,
        details::{Object, ObjectKind, SystemObjects},
    },
    theme,
};

const OBJECT_KINDS: [ObjectKind; 3] = [ObjectKind::Function, ObjectKind::Sequence, ObjectKind::Type];

/// What a row of the tree stands for.
#[derive(Clone, Debug)]
pub enum Node {
    Database {
        is_connecting: bool,
        error: Option<SharedString>,
    },
    /// The folder of the databases without anything in them.
    EmptyDatabases,
    Schema {
        name: String,
    },
    /// The folder of the functions, sequences or types of a schema.
    Objects {
        count: u64,
        is_loading: bool,
    },
    /// A folder too: its columns.
    Relation(Relation),
    Column {
        data_type: SharedString,
        is_in_key: bool,
    },
    Object(Object),
    /// Says what went wrong. Choosing it tries again.
    Failure {
        error: SharedString,
    },
    /// Says that there is nothing here.
    Hint,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub database: String,
    pub node: Node,
}

/// Of every row of the tree.
pub const ROW_HEIGHT: Pixels = px(28.);

/// Which folders the person opened or closed. The others are as they start.
pub type Toggled = HashMap<SharedString, bool>;

#[derive(Default)]
pub struct Outline {
    pub items: Vec<TreeItem>,
    pub rows: HashMap<SharedString, Row>,
}

pub fn database_row(database: &str) -> SharedString {
    row_id(&["database", database])
}

pub fn objects_row(database: &str, schema: &str, kind: ObjectKind) -> SharedString {
    row_id(&["objects", database, schema, objects_label(kind)])
}

pub fn relation_row(database: &str, relation: &Relation) -> SharedString {
    row_id(&["relation", database, &relation.id])
}

/// The folders to open so that a relation is on screen.
pub fn folders_around(database: &str, relation: &Relation) -> [SharedString; 2] {
    [database_row(database), schema_row(database, &relation.schema)]
}

pub fn object_row(database: &str, object: &Object) -> SharedString {
    row_id(&["object", &objects_row(database, &object.schema, object.kind), &object.id])
}

fn schema_row(database: &str, schema: &str) -> SharedString {
    row_id(&["schema", database, schema])
}

/// The separator cannot be typed into a name by accident, so two rows never share an id.
fn row_id(parts: &[&str]) -> SharedString {
    parts.join("\u{1f}").into()
}

/// The only database has no row: the heading above the tree carries its name. A search leaves only what it
/// found, with every folder around it open.
pub fn outline(databases: &[Database], search: &str, toggled: &Toggled) -> Outline {
    let search = search.trim().to_lowercase();
    let is_only_database = databases.len() == 1;
    let mut builder = Builder { outline: Outline::default(), search, toggled };
    let mut items = Vec::new();
    let (empty, used): (Vec<_>, Vec<_>) = databases.iter().partition(|database| database.is_empty);
    for database in used {
        if is_only_database {
            items.extend(builder.inside_database(database));
        } else {
            items.extend(builder.database(database));
        }
    }
    items.extend(builder.empty_databases(&empty));
    builder.outline.items = items;
    builder.outline
}

struct Builder<'a> {
    outline: Outline,
    /// In lower case. Empty to show everything.
    search: String,
    toggled: &'a Toggled,
}

impl Builder<'_> {
    fn is_searching(&self) -> bool {
        !self.search.is_empty()
    }

    fn is_found(&self, name: &str) -> bool {
        name.to_lowercase().contains(&self.search)
    }

    fn is_toggled_open(&self, id: &SharedString) -> bool {
        self.toggled.get(id).copied().unwrap_or(false)
    }

    fn add(
        &mut self,
        id: SharedString,
        label: impl Into<SharedString>,
        database: &str,
        node: Node,
    ) -> TreeItem {
        self.outline.rows.insert(id.clone(), Row { database: database.to_owned(), node });
        TreeItem::new(id, label)
    }

    fn empty_databases(&mut self, databases: &[&Database]) -> Option<TreeItem> {
        let first = databases.first()?;
        let id = row_id(&["empty databases"]);
        let is_open = self.is_searching() || self.is_toggled_open(&id);
        let mut items = Vec::new();
        for database in databases {
            // One that was opened since may have something in it.
            if is_open {
                items.extend(self.database(database));
            }
        }
        if self.is_searching() && items.is_empty() {
            return None;
        }
        let count = databases.len();
        let label = if count == 1 { tr!("1 empty database") } else { tr!("%{count} empty databases", count) };
        let folder = self.add(id, label, &first.name, Node::EmptyDatabases);
        Some(folder.folder(true).expanded(is_open).children(items))
    }

    fn database(&mut self, database: &Database) -> Option<TreeItem> {
        let name = &database.name;
        let id = database_row(name);
        let is_open = self.is_searching() || self.is_toggled_open(&id);
        let items = if is_open { self.inside_database(database) } else { Vec::new() };
        if self.is_searching() && items.is_empty() {
            return None;
        }
        let error = match &database.progress {
            Progress::Failed(error) => Some(error.clone().into()),
            _ => None,
        };
        let is_connecting = matches!(database.progress, Progress::Connecting { .. });
        let folder = self.add(id, name.clone(), name, Node::Database { is_connecting, error });
        Some(folder.folder(true).expanded(is_open).children(items))
    }

    fn inside_database(&mut self, database: &Database) -> Vec<TreeItem> {
        let name = &database.name;
        let mut items = Vec::new();
        if let Progress::Failed(error) = &database.progress
            && !self.is_searching()
        {
            let node = Node::Failure { error: error.clone().into() };
            items.push(self.add(row_id(&["failure", name]), tr!("Could not connect. Try again"), name, node));
        }
        if let Some(contents) = &database.contents {
            items.extend(self.contents(name, contents));
        }
        items
    }

    /// The only schema with something in it has no row.
    fn contents(&mut self, database: &str, contents: &Contents) -> Vec<TreeItem> {
        let counts = contents.object_counts.as_deref().unwrap_or_default();
        let schemas: BTreeSet<&str> = contents
            .relations
            .iter()
            .map(|relation| relation.schema.as_str())
            .chain(counts.iter().map(|count| count.schema.as_str()))
            .collect();
        let has_schema_rows = schemas.len() > 1 || contents.system.is_some();
        let mut items = Vec::new();
        for schema in schemas {
            if !has_schema_rows {
                items.extend(self.inside_schema(database, schema, contents));
                continue;
            }
            let is_open = self.toggled.get(&schema_row(database, schema)).copied().unwrap_or(true);
            let children = if is_open || self.is_searching() {
                self.inside_schema(database, schema, contents)
            } else {
                Vec::new()
            };
            items.extend(self.schema(database, schema, is_open, children));
        }
        if let Some(system) = &contents.system {
            items.extend(self.system_schemas(database, system, contents));
        }
        if items.is_empty() && !self.is_searching() {
            items.push(
                self.add(row_id(&["empty", database]), tr!("Empty"), database, Node::Hint).disabled(true),
            );
        }
        if let Err(error) = &contents.object_counts
            && !self.is_searching()
        {
            let node = Node::Failure { error: error.clone().into() };
            items.push(self.add(
                row_id(&["uncounted", database]),
                tr!("Functions could not be listed"),
                database,
                node,
            ));
        }
        items
    }

    /// None when a search found nothing in it.
    fn schema(
        &mut self,
        database: &str,
        schema: &str,
        is_open: bool,
        children: Vec<TreeItem>,
    ) -> Option<TreeItem> {
        if self.is_searching() && children.is_empty() {
            return None;
        }
        let id = schema_row(database, schema);
        let folder = self.add(id, schema.to_owned(), database, Node::Schema { name: schema.to_owned() });
        Some(folder.folder(true).expanded(is_open || self.is_searching()).children(children))
    }

    /// The server's own schemas, and those with nothing in them.
    fn system_schemas(
        &mut self,
        database: &str,
        system: &SystemObjects,
        contents: &Contents,
    ) -> Vec<TreeItem> {
        let names: BTreeSet<&str> = system
            .empty_schemas
            .iter()
            .map(String::as_str)
            .chain(system.relations.iter().map(|relation| relation.schema.as_str()))
            .collect();
        let mut items = Vec::new();
        for schema in names {
            let id = schema_row(database, schema);
            let is_open = self.is_searching() || self.is_toggled_open(&id);
            let mut children = Vec::new();
            for relation in system.relations.iter().filter(|relation| relation.schema == schema) {
                if is_open && self.is_found(&relation.name) {
                    children.push(self.relation(database, relation, contents));
                }
            }
            if is_open && children.is_empty() && !self.is_searching() {
                let hint = self.add(row_id(&["empty", database, schema]), tr!("Empty"), database, Node::Hint);
                children.push(hint.disabled(true));
            }
            items.extend(self.schema(database, schema, is_open, children));
        }
        items
    }

    /// Tables, then views, then a folder for each other kind.
    fn inside_schema(&mut self, database: &str, schema: &str, contents: &Contents) -> Vec<TreeItem> {
        let mut found: Vec<&Relation> = contents
            .relations
            .iter()
            .filter(|relation| relation.schema == schema && self.is_found(&relation.name))
            .collect();
        // Keeps the order by name within each.
        found.sort_by_key(|relation| is_view(relation.kind));
        let mut items: Vec<TreeItem> =
            found.into_iter().map(|relation| self.relation(database, relation, contents)).collect();
        for kind in OBJECT_KINDS {
            items.extend(self.objects_folder(database, schema, kind, contents));
        }
        items
    }

    fn relation(&mut self, database: &str, relation: &Relation, contents: &Contents) -> TreeItem {
        let id = relation_row(database, relation);
        // Not opened by a search, which would load the columns of every table it finds.
        let is_open = self.is_toggled_open(&id);
        let mut children = Vec::new();
        if is_open && let Some(list) = contents.columns.get(&relation.id) {
            children = self.columns(database, &id, list);
        }
        let row = self.add(id, relation.name.clone(), database, Node::Relation(relation.clone()));
        row.folder(true).expanded(is_open).children(children)
    }

    fn columns(&mut self, database: &str, relation_id: &str, list: &ColumnList) -> Vec<TreeItem> {
        match list {
            ColumnList::Loading { .. } => Vec::new(),
            ColumnList::Failed(error) => {
                let node = Node::Failure { error: error.clone().into() };
                let id = row_id(&["failure", relation_id]);
                vec![self.add(id, tr!("Could not be listed. Try again"), database, node)]
            }
            ColumnList::Loaded(table) => {
                let columns = table.columns.iter().map(|column| {
                    let is_in_key = table.key.iter().any(|key| key.name == column.name);
                    let node = Node::Column { data_type: column.data_type.clone().into(), is_in_key };
                    let id = row_id(&["column", relation_id, &column.name]);
                    self.add(id, column.name.clone(), database, node)
                });
                columns.collect()
            }
        }
    }

    /// None when there are none, and while searching when none of the listed ones was found.
    fn objects_folder(
        &mut self,
        database: &str,
        schema: &str,
        kind: ObjectKind,
        contents: &Contents,
    ) -> Option<TreeItem> {
        let counts = contents.object_counts.as_deref().unwrap_or_default();
        let count = counts.iter().find(|count| count.schema == schema && count.kind == kind)?.count;
        let id = objects_row(database, schema, kind);
        let is_open = self.is_searching() || self.is_toggled_open(&id);
        let list = contents.objects.get(&(schema.to_owned(), kind)).filter(|_| is_open);
        let children = list.map(|list| self.objects(database, &id, list)).unwrap_or_default();
        if self.is_searching() && children.is_empty() {
            return None;
        }
        // While searching, how many were found says more than how many there are.
        let count = if self.is_searching() { children.len() as u64 } else { count };
        let is_loading = matches!(list, Some(ObjectList::Loading { .. }));
        let folder = self.add(id, tr!(objects_label(kind)), database, Node::Objects { count, is_loading });
        Some(folder.folder(true).expanded(is_open).children(children))
    }

    fn objects(&mut self, database: &str, folder_id: &str, list: &ObjectList) -> Vec<TreeItem> {
        match list {
            ObjectList::Loading { .. } => Vec::new(),
            ObjectList::Failed(_) if self.is_searching() => Vec::new(),
            ObjectList::Failed(error) => {
                let node = Node::Failure { error: error.clone().into() };
                let id = row_id(&["failure", folder_id]);
                vec![self.add(id, tr!("Could not be listed. Try again"), database, node)]
            }
            ObjectList::Loaded(objects) => {
                let mut items = Vec::new();
                for object in objects {
                    if self.is_found(&object.name) {
                        let id = row_id(&["object", folder_id, &object.id]);
                        items.push(self.add(id, object.name.clone(), database, Node::Object(object.clone())));
                    }
                }
                items
            }
        }
    }
}

pub fn is_view(kind: RelationKind) -> bool {
    matches!(kind, RelationKind::View | RelationKind::MaterializedView)
}

/// In English, because it names the row too.
fn objects_label(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Function => phrase!("Functions"),
        ObjectKind::Sequence => phrase!("Sequences"),
        ObjectKind::Type => phrase!("Types"),
    }
}

// Drawing

pub fn relation_icon(kind: RelationKind) -> IconName {
    match kind {
        RelationKind::View | RelationKind::MaterializedView => IconName::Eye,
        RelationKind::ForeignTable => IconName::Link,
        RelationKind::Collection => IconName::Boxes,
        RelationKind::Keys => IconName::Key,
        _ => IconName::Table2,
    }
}

pub fn relation_label(kind: RelationKind) -> String {
    match kind {
        RelationKind::View => tr!("view"),
        RelationKind::MaterializedView => tr!("materialized view"),
        RelationKind::ForeignTable => tr!("foreign table"),
        RelationKind::Collection => tr!("collection"),
        RelationKind::Keys => tr!("keys"),
        _ => tr!("table"),
    }
}

pub fn object_icon(kind: ObjectKind) -> IconName {
    match kind {
        ObjectKind::Function => IconName::SquareFunction,
        ObjectKind::Sequence => IconName::ListOrdered,
        ObjectKind::Type => IconName::Shapes,
    }
}

pub fn object_label(kind: ObjectKind) -> String {
    match kind {
        ObjectKind::Function => tr!("function"),
        ObjectKind::Sequence => tr!("sequence"),
        ObjectKind::Type => tr!("type"),
    }
}

/// How far a level of the tree moves to the right. A table then starts under the icon of its database.
const LEVEL: f32 = 20.;

/// `is_current` marks the database that queries go to. `toggle` opens and closes the columns of a table.
pub fn render_row(
    index: usize,
    entry: &TreeEntry,
    row: &Row,
    is_current: bool,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> ListItem {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let name = entry.item().label.clone();
    let chevron = || {
        let icon = if entry.is_expanded() { IconName::ChevronDown } else { IconName::ChevronRight };
        Icon::new(icon).with_size(px(12.)).text_color(muted)
    };
    let icon = |icon: IconName| Icon::new(icon).with_size(px(16.)).text_color(muted);

    let mut color: Hsla = theme.foreground;
    let mut detail = SharedString::default();
    let mut is_busy = false;
    let mut problem = None;
    let mut icons = Vec::new();
    let mut kind = String::new();
    match &row.node {
        Node::Database { is_connecting, error } => {
            is_busy = *is_connecting;
            problem = error.clone();
            icons = vec![chevron().into_any_element(), icon(IconName::Database).into_any_element()];
            kind = tr!("database");
        }
        Node::EmptyDatabases => {
            color = muted;
            icons = vec![chevron().into_any_element()];
        }
        Node::Schema { .. } => {
            icons = vec![chevron().into_any_element()];
            kind = tr!("schema");
        }
        Node::Objects { count, is_loading } => {
            color = muted;
            is_busy = *is_loading;
            detail = short_count(*count).into();
            icons = vec![chevron().into_any_element()];
        }
        Node::Relation(relation) => {
            detail = relation.estimated_rows.map(short_count).unwrap_or_default().into();
            kind = relation_label(relation.kind);
            // The icon turns into the arrow under the pointer, so that no row needs room for both.
            let arrow = div()
                .id(("tree-toggle", index))
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .invisible()
                .group_hover("tree-row", |this| this.visible())
                .child(chevron())
                .on_click(toggle);
            let resting = div().group_hover("tree-row", |this| this.invisible());
            let resting = resting.child(icon(relation_icon(relation.kind)));
            icons = vec![div().relative().size_4().child(resting).child(arrow).into_any_element()];
        }
        Node::Column { data_type, .. } => {
            color = muted;
            detail = data_type.clone();
            kind = tr!("column");
        }
        Node::Object(object) => {
            icons = vec![icon(object_icon(object.kind)).into_any_element()];
            kind = object_label(object.kind);
        }
        Node::Failure { error } => {
            color = theme.danger;
            problem = Some(error.clone());
            icons = vec![icon(IconName::RefreshCw).into_any_element()];
        }
        Node::Hint => color = muted,
    }
    let is_key = matches!(row.node, Node::Column { is_in_key: true, .. });
    let is_current_database = is_current && matches!(row.node, Node::Database { .. });
    let accessible_name = if kind.is_empty() { name.clone() } else { format!("{name}, {kind}").into() };
    let content = h_flex()
        .id(("tree-content", index))
        .w_full()
        .min_w_0()
        .gap_2()
        .text_sm()
        .children(icons.into_iter().map(|icon| div().flex_shrink_0().child(icon)))
        .child(
            Label::new(name)
                .id(("tree-row", index))
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(color)
                .when(is_current_database, |this| this.font_medium()),
        )
        .when(is_busy, |this| this.child(Spinner::new().xsmall()))
        .when(is_key, |this| this.child(icon(IconName::Key).with_size(px(12.))))
        .when(!is_busy && !detail.is_empty(), |this| {
            let detail = div().max_w(px(110.)).truncate().child(detail);
            this.child(detail.flex_shrink_0().text_xs().text_color(theme::faint()))
        })
        .when_some(problem, |this, problem| {
            this.tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(problem.clone()).build(window, cx)
            })
        });
    ListItem::new(index)
        .accessibility_label(accessible_name)
        .group("tree-row")
        .h(ROW_HEIGHT)
        .py_0()
        .pr_2()
        .pl(px(8.) + px(LEVEL) * entry.depth() as f32)
        .child(content)
}

/// Such as "870", "12K" or "3.4M". It is an estimate, so more digits would only pretend.
fn short_count(count: u64) -> String {
    for (size, unit) in [(1_000_000_000, "B"), (1_000_000, "M"), (1_000, "K")] {
        if count >= size {
            let whole = count / size;
            let tenth = count % size * 10 / size;
            let shows_tenth = whole < 10 && tenth > 0;
            return if shows_tenth { format!("{whole}.{tenth}{unit}") } else { format!("{whole}{unit}") };
        }
    }
    count.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::details::ObjectCount;

    fn relation(schema: &str, name: &str, kind: RelationKind) -> Relation {
        Relation {
            id: format!("{schema}.{name}"),
            schema: schema.into(),
            name: name.into(),
            kind,
            estimated_rows: None,
        }
    }

    fn database(name: &str, relations: Vec<Relation>, counts: Vec<ObjectCount>) -> Database {
        let contents = Contents::new(relations, Ok(counts));
        Database { contents: Some(contents), ..Database::new(name.into()) }
    }

    /// One line per row that is on screen, indented by its depth.
    fn lines(items: &[TreeItem]) -> Vec<String> {
        let mut lines = Vec::new();
        for item in items {
            lines.push(item.label.to_string());
            if item.is_expanded() {
                lines.extend(self::lines(&item.children).iter().map(|line| format!(" {line}")));
            }
        }
        lines
    }

    #[test]
    fn the_only_database_and_the_only_schema_have_no_row() {
        use RelationKind::{Table, View};
        let relations = vec![relation("public", "active", View), relation("public", "orders", Table)];
        let sequences = ObjectCount { schema: "public".into(), kind: ObjectKind::Sequence, count: 2 };
        let mut databases = vec![database("shop", relations.clone(), vec![sequences])];
        let shown = |databases: &[Database]| lines(&outline(databases, "", &Toggled::new()).items);
        assert_eq!(shown(&databases), ["orders", "active", "Sequences"]);

        let mut more_relations = relations;
        more_relations.insert(0, relation("audit", "events", Table));
        databases[0] = database("shop", more_relations, vec![]);
        assert_eq!(shown(&databases), ["audit", " events", "public", " orders", " active"]);

        databases.push(Database::new("closed".into()));
        assert_eq!(shown(&databases), ["shop", "closed"]);
    }

    #[test]
    fn a_search_opens_the_folders_around_what_it_found() {
        use RelationKind::Table;
        let shop = database("shop", vec![relation("public", "Orders", Table)], vec![]);
        let relations = vec![relation("audit", "events", Table), relation("public", "orders", Table)];
        let databases = [database("crm", relations, vec![]), shop, Database::new("closed".into())];
        let found = outline(&databases, " ORD ", &Toggled::new());
        assert_eq!(lines(&found.items), ["crm", " public", "  orders", "shop", " Orders"]);
    }

    #[test]
    fn system_schemas_come_last_and_closed() {
        let mut shop = database("", vec![relation("public", "orders", RelationKind::Table)], vec![]);
        shop.contents.as_mut().unwrap().system = Some(SystemObjects {
            relations: vec![relation("pg_catalog", "pg_class", RelationKind::Table)],
            empty_schemas: vec!["drafts".into()],
        });
        let toggled = Toggled::from([(schema_row("", "drafts"), true)]);
        let shown = lines(&outline(&[shop], "", &toggled).items);
        assert_eq!(shown, ["public", " orders", "drafts", " Empty", "pg_catalog"]);
    }

    #[test]
    fn databases_without_anything_share_a_row() {
        let mut databases = ["0", "1", "2"].map(|name| Database::new(name.into()));
        databases[1].is_empty = true;
        databases[2].is_empty = true;
        assert_eq!(lines(&outline(&databases, "", &Toggled::new()).items), ["0", "2 empty databases"]);
        let toggled = Toggled::from([(row_id(&["empty databases"]), true)]);
        let shown = lines(&outline(&databases, "", &toggled).items);
        assert_eq!(shown, ["0", "2 empty databases", " 1", " 2"]);
    }

    #[test]
    fn an_empty_database_says_so() {
        let empty = database("", vec![], vec![]);
        assert_eq!(lines(&outline(&[empty], "", &Toggled::new()).items), ["Empty"]);
    }

    #[test]
    fn counts_are_short() {
        let shown = [0, 999, 1_000, 1_250, 12_900, 3_400_000, 1_000_000_000].map(short_count);
        assert_eq!(shown, ["0", "999", "1K", "1.2K", "12K", "3.4M", "1B"]);
    }
}
