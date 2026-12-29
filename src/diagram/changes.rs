//! What turns one database into another, as steps a person can read and leave out.
//!
//! The order is safe: what others need is made first, and what others use is removed last. Nothing here runs.

use std::collections::HashSet;

use anyhow::{Result, bail};

use super::{
    model::{
        Action, Check, Column, DefaultValue, Design, End, Enum, Index, IndexValue, Name, Relation,
        RelationKind, Table,
    },
    sql::{Dialect, check_name, usual_expression},
    types::{counting_type, keeps_every_value, usual_type},
};

#[derive(Clone, Debug)]
pub struct Step {
    /// One line for a person.
    pub title: String,
    pub risk: Risk,
    change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    None,
    /// It can fail, but nothing is lost.
    MayFail(String),
    /// Left out unless the person chooses it.
    LosesData(String),
    /// This engine has no statement for it.
    Impossible(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rename {
    Table { from: Name, to: Name },
    Column { table: Name, from: String, to: String },
}

/// What a person said about a possible rename.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub rename: Rename,
    pub is_same: bool,
}

#[derive(Debug)]
pub struct Difference {
    pub steps: Vec<Step>,
    /// Must be answered before anything is run.
    pub questions: Vec<Rename>,
    dialect: Dialect,
    live: Design,
}

#[derive(Clone, Debug)]
enum Change {
    CreateSchema(String),
    CreateEnum(Enum),
    AddEnumValue { item: Name, value: String, after: Option<String> },
    Rename(Rename),
    DropRelation(Relation),
    DropIndex { table: Name, index: Index },
    DropCheck { table: Name, check: Check },
    CreateTable { table: Table, relations: Vec<Relation> },
    AddColumn { table: Name, column: Column },
    SetType { table: Name, column: String, data_type: String },
    SetRequired { table: Name, column: String, is_required: bool },
    SetDefault { table: Name, column: String, default: Option<DefaultValue> },
    SetIncrements { table: Name, column: String, increments: bool },
    SetTableNote { table: Name, note: Option<String> },
    SetColumnNote { table: Name, column: String, note: Option<String> },
    SetPrimaryKey { table: Name, columns: Vec<String> },
    DropColumn { table: Name, column: String },
    AddIndex { table: Name, index: Index },
    AddCheck { table: Name, check: Check },
    AddRelation(Relation),
    ChangeRelation { old: Relation, new: Relation },
    DropTable(Name),
    DropEnum(Name),
}

/// What is sent, in one piece: PostgreSQL and SQLite then keep all of it or nothing.
pub fn as_one_text(statements: &[String], dialect: Dialect) -> String {
    let text = statements.join(";\n\n");
    match dialect {
        // Elsewhere a text of several statements is one transaction by itself, or there is none.
        // shortcut: the review takes BEGIN for something that may destroy, and so asks for the typed name even
        // when tables are only added. Better once `guard::classify` knows a transaction around safe statements.
        Dialect::Sqlite if statements.len() > 1 => format!("BEGIN;\n\n{text};\n\nCOMMIT"),
        _ => text,
    }
}

/// The statements that build a design in an empty database.
pub fn create_all(design: &Design, dialect: Dialect) -> Result<Vec<String>> {
    let difference = compare(&Design::default(), design, dialect, &[])?;
    difference.sql(&vec![true; difference.steps.len()])
}

pub fn compare(live: &Design, wanted: &Design, dialect: Dialect, answers: &[Answer]) -> Result<Difference> {
    let live = prepare(live, dialect)?;
    let wanted = prepare(wanted, dialect)?;
    let mut comparison =
        Comparison { now: live.clone(), wanted, dialect, answers, questions: Vec::new(), steps: Vec::new() };
    comparison.run();
    Ok(Difference { steps: comparison.steps, questions: comparison.questions, dialect, live })
}

// The same words on both sides

/// A design as this engine would hold it: real types, no enums where there are none, a table for every many to
/// many relation, and no relation that is only drawn.
fn prepare(design: &Design, dialect: Dialect) -> Result<Design> {
    let mut design = design.clone();
    design.relations.retain(|relation| !relation.is_inactive);
    expand_many_to_many(&mut design);
    let enums = design.enums.clone();
    for table in &mut design.tables {
        if table.columns.is_empty() {
            bail!(said!("%{table} has no columns", table = table.name));
        }
        for column in &mut table.columns {
            if let Some(counting) = counting_type(&column.data_type) {
                column.data_type = counting.to_owned();
                column.increments = true;
                column.is_required = true;
            }
            let base = column.data_type.trim_end_matches("[]");
            column.data_type = match enums.iter().find(|item| item.name.to_string() == base) {
                Some(_) if dialect.is_mysql() && base != column.data_type => "json".to_owned(),
                Some(item) => format!("{}{}", dialect.enum_type(item), &column.data_type[base.len()..]),
                None => usual_type(&column.data_type, dialect),
            };
            let is_true_or_false = column.data_type == "tinyint(1)";
            if let Some(DefaultValue::Literal(literal)) = &mut column.default {
                match literal.as_str() {
                    "null" => column.default = None,
                    "true" if is_true_or_false => *literal = "1".to_owned(),
                    "false" if is_true_or_false => *literal = "0".to_owned(),
                    _ => {}
                }
            }
        }
        // SQLite counts up in every key of one INTEGER column, whether the design says so or not.
        if let (Dialect::Sqlite, [key]) = (dialect, table.primary_key.as_slice())
            && let Some(column) = table.columns.iter_mut().find(|column| column.name == *key)
            && column.data_type.eq_ignore_ascii_case("integer")
        {
            column.increments = true;
            column.is_required = true;
        }
        for index in &mut table.indexes {
            let is_usual = index.method.as_deref() == Some("btree");
            if is_usual || dialect != Dialect::Postgres {
                index.method = None;
            }
        }
    }
    if dialect != Dialect::Postgres {
        design.enums.clear();
    }
    Ok(design)
}

fn expand_many_to_many(design: &mut Design) {
    let (between, others): (Vec<_>, Vec<_>) = std::mem::take(&mut design.relations)
        .into_iter()
        .partition(|one| one.kind == RelationKind::ManyToMany);
    design.relations = others;
    for relation in between {
        let (left, right) = (&relation.from, &relation.to);
        let mut name = Name::new(&left.table.schema, &format!("{}_{}", left.table.name, right.table.name));
        while design.table(&name).is_some() {
            name.name.push_str("_link");
        }
        let mut table = Table { name: name.clone(), ..Table::default() };
        for end in [left, right] {
            let columns_there =
                end.columns.iter().filter_map(|column| design.table(&end.table)?.column(column));
            let mut columns = Vec::new();
            for column in columns_there {
                let mut own = format!("{}_{}", end.table.name, column.name);
                if table.column(&own).is_some() {
                    own.push_str("_2");
                }
                let data_type = counting_type(&column.data_type).unwrap_or(&column.data_type).to_owned();
                table.primary_key.push(own.clone());
                columns.push(own.clone());
                table.columns.push(Column { name: own, data_type, is_required: true, ..Column::default() });
            }
            design.relations.push(Relation {
                name: None,
                from: End { table: name.clone(), columns, is_optional: false },
                to: end.clone(),
                kind: RelationKind::ManyToOne,
                on_delete: relation.on_delete,
                on_update: relation.on_update,
                color: None,
                note: None,
                is_inactive: false,
            });
        }
        design.tables.push(table);
    }
}

fn is_same_default(a: Option<&DefaultValue>, b: Option<&DefaultValue>) -> bool {
    let text = |value: &DefaultValue| match value {
        DefaultValue::Text(text) | DefaultValue::Literal(text) => text.clone(),
        DefaultValue::Expression(expression) => usual_expression(expression),
    };
    let (Some(a), Some(b)) = (a, b) else { return a.is_none() && b.is_none() };
    let (a, b) = (text(a), text(b));
    // 0 and 0.00 are the same.
    a == b || a.parse::<f64>().ok().zip(b.parse::<f64>().ok()).is_some_and(|(a, b)| a == b)
}

fn is_same_index(a: &Index, b: &Index) -> bool {
    let value = |index: &Index| -> Vec<(String, bool)> {
        let parts = index.parts.iter().map(|part| match &part.value {
            IndexValue::Column(column) => (column.clone(), part.is_descending),
            IndexValue::Expression(expression) => (usual_expression(expression), part.is_descending),
        });
        parts.collect()
    };
    a.is_unique == b.is_unique && a.method == b.method && value(a) == value(b)
}

fn is_same_check(table: &Name, a: &Check, b: &Check) -> bool {
    check_name(table, a) == check_name(table, b)
        || usual_expression(&a.expression) == usual_expression(&b.expression)
}

fn has_same_ends(a: &Relation, b: &Relation) -> bool {
    let ends = |relation: &Relation| {
        let (from, to) = (relation.from.clone(), relation.to.clone());
        (from.table, from.columns, to.table, to.columns)
    };
    ends(a) == ends(b)
}

/// What the server really does.
fn effect(action: Option<Action>, dialect: Dialect) -> Action {
    match action {
        None => Action::NoAction,
        // MySQL has only one of the two under both names.
        Some(Action::Restrict) if dialect.is_mysql() => Action::NoAction,
        Some(action) => action,
    }
}

fn describe(relation: &Relation) -> String {
    let end = |end: &End| format!("{}.{}", end.table, end.columns.join(", "));
    tr!("%{from} to %{to}", from = end(&relation.from), to = end(&relation.to))
}

fn describe_index(table: &Name, index: &Index) -> String {
    let parts = index.parts.iter().map(|part| match &part.value {
        IndexValue::Column(value) | IndexValue::Expression(value) => value.as_str(),
    });
    let kind = if index.is_unique { tr!("unique index") } else { tr!("index") };
    tr!("%{kind} on %{table} (%{parts})", kind, table, parts = parts.collect::<Vec<_>>().join(", "))
}

// Finding the steps

struct Comparison<'a> {
    /// The live database, with the renames so far.
    now: Design,
    wanted: Design,
    dialect: Dialect,
    answers: &'a [Answer],
    questions: Vec<Rename>,
    steps: Vec<Step>,
}

impl Comparison<'_> {
    fn add(&mut self, title: impl Into<String>, risk: Risk, change: Change) {
        self.steps.push(Step { title: title.into(), risk, change });
    }

    /// For what SQLite cannot do to a table that exists.
    fn unless_sqlite(&self, risk: Risk) -> Risk {
        if self.dialect == Dialect::Sqlite {
            return Risk::Impossible(tr!("SQLite cannot change this in a table that exists"));
        }
        risk
    }

    fn run(&mut self) {
        self.find_renames();
        // A database can hold tables of others. Only the schemas the design speaks about are compared.
        let schemas: HashSet<_> = self.wanted.tables.iter().map(|table| table.name.schema.clone()).collect();
        let now = self.now.clone();
        let wanted = self.wanted.clone();
        let is_new = |table: &&Table| now.table(&table.name).is_none();
        let gone: Vec<_> = now
            .tables
            .iter()
            .filter(|table| wanted.table(&table.name).is_none() && schemas.contains(&table.name.schema))
            .collect();
        let kept: Vec<_> =
            wanted.tables.iter().filter_map(|table| Some((now.table(&table.name)?, table))).collect();

        self.create_schemas(&now, &wanted);
        self.compare_enums(&now, &wanted);
        self.remove_relations(&now, &wanted, &schemas);
        for (old, new) in &kept {
            self.remove_indexes_and_checks(old, new);
        }
        for table in wanted.tables.iter().filter(is_new) {
            // Only SQLite needs them inside the table. The others get them last.
            let own = |relation: &&Relation| relation.from.table == table.name;
            let relations = wanted.relations.iter().filter(own).cloned().collect();
            let change = Change::CreateTable { table: table.clone(), relations };
            self.add(tr!("Create table %{table}", table = table.name), Risk::None, change);
        }
        for (old, new) in &kept {
            self.add_columns(old, new);
        }
        for (old, new) in &kept {
            self.change_columns(old, new);
        }
        for (old, new) in &kept {
            self.drop_columns(old, new);
        }
        for (old, new) in &kept {
            self.add_indexes_and_checks(old, new);
        }
        self.add_relations(&now, &wanted);
        for table in gone {
            let links = now.relations.iter().filter(|one| {
                (one.to.table == table.name || one.from.table == table.name) && one.from.table != one.to.table
            });
            let mut reason = tr!("All its rows are deleted");
            for link in links {
                reason.push_str(&tr!(". Also removes the relation %{link}", link = describe(link)));
            }
            let title = tr!("Drop table %{table}", table = table.name);
            self.add(title, Risk::LosesData(reason), Change::DropTable(table.name.clone()));
        }
        for item in now.enums.iter().filter(|item| !wanted.enums.iter().any(|kept| kept.name == item.name)) {
            if schemas.contains(&item.name.schema) {
                let risk = Risk::LosesData(tr!("Fails while a column still uses it"));
                self.add(
                    tr!("Drop type %{item}", item = item.name),
                    risk,
                    Change::DropEnum(item.name.clone()),
                );
            }
        }
    }

    // Renames

    fn find_renames(&mut self) {
        let schemas: HashSet<_> = self.wanted.tables.iter().map(|table| table.name.schema.clone()).collect();
        let now = self.now.clone();
        let is_gone =
            |table: &&Table| self.wanted.table(&table.name).is_none() && schemas.contains(&table.name.schema);
        let gone: Vec<_> = now.tables.iter().filter(is_gone).collect();
        let new: Vec<_> =
            self.wanted.tables.iter().filter(|table| now.table(&table.name).is_none()).cloned().collect();
        let mut pairs = Vec::new();
        for from in &gone {
            for to in new.iter().filter(|to| to.name.schema == from.name.schema) {
                let likeness = table_likeness(from, to);
                if likeness >= 0.5 {
                    let rename = Rename::Table { from: from.name.clone(), to: to.name.clone() };
                    pairs.push((likeness, from.name.to_string(), to.name.to_string(), rename));
                }
            }
        }
        self.settle(pairs);

        for wanted in self.wanted.tables.clone() {
            let Some(table) = self.now.table(&wanted.name).cloned() else { continue };
            let mut pairs = Vec::new();
            for from in table.columns.iter().filter(|column| wanted.column(&column.name).is_none()) {
                for to in wanted.columns.iter().filter(|column| table.column(&column.name).is_none()) {
                    let likeness = name_likeness(&from.name, &to.name);
                    if from.data_type == to.data_type || likeness >= 0.6 {
                        let rename = Rename::Column {
                            table: table.name.clone(),
                            from: from.name.clone(),
                            to: to.name.clone(),
                        };
                        pairs.push((likeness, from.name.clone(), to.name.clone(), rename));
                    }
                }
            }
            self.settle(pairs);
        }
    }

    /// Takes the likeliest pairs first and each name once, then follows the answers or asks.
    fn settle(&mut self, mut pairs: Vec<(f32, String, String, Rename)>) {
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut settled = HashSet::new();
        // What a person said counts before any guess.
        let answers = self.answers;
        let is_same =
            |rename: &Rename| answers.iter().find(|one| one.rename == *rename).map(|one| one.is_same);
        pairs.sort_by_key(|pair| is_same(&pair.3) != Some(true));
        for (_, from, to, rename) in pairs {
            let ends = [format!("from {from}"), format!("to {to}")];
            if is_same(&rename) == Some(false) || ends.iter().any(|end| settled.contains(end)) {
                continue;
            }
            settled.extend(ends);
            if is_same(&rename).is_none() {
                self.questions.push(rename);
                continue;
            }
            apply_rename(&mut self.now, &rename);
            let title = match &rename {
                Rename::Table { from, to } => tr!("Rename table %{from} to %{to}", from, to),
                Rename::Column { table, from, to } => {
                    tr!("Rename %{table}.%{from} to %{to}", table, from, to)
                }
            };
            self.add(title, Risk::None, Change::Rename(rename));
        }
    }

    // Schemas and enums

    fn create_schemas(&mut self, now: &Design, wanted: &Design) {
        let names = |design: &Design| -> Vec<String> {
            let tables = design.tables.iter().map(|table| table.name.schema.clone());
            tables.chain(design.enums.iter().map(|item| item.name.schema.clone())).collect()
        };
        let mut known: HashSet<_> = names(now).into_iter().collect();
        known.insert(String::new());
        for schema in names(wanted) {
            if known.insert(schema.clone()) {
                self.add(tr!("Create schema %{schema}", schema), Risk::None, Change::CreateSchema(schema));
            }
        }
    }

    fn compare_enums(&mut self, now: &Design, wanted: &Design) {
        for item in &wanted.enums {
            let Some(old) = now.enums.iter().find(|old| old.name == item.name) else {
                self.add(
                    tr!("Create type %{item}", item = item.name),
                    Risk::None,
                    Change::CreateEnum(item.clone()),
                );
                continue;
            };
            let has = |item: &Enum, name: &str| item.values.iter().any(|value| value.name == name);
            let mut after = None;
            for value in &item.values {
                if !has(old, &value.name) {
                    let title = tr!("Add %{value} to type %{item}", value = value.name, item = item.name);
                    let change = Change::AddEnumValue {
                        item: item.name.clone(),
                        value: value.name.clone(),
                        after: after.clone(),
                    };
                    self.add(title, Risk::None, change);
                }
                after = Some(value.name.clone());
            }
            for value in old.values.iter().filter(|value| !has(item, &value.name)) {
                let title = tr!("Remove %{value} from type %{item}", value = value.name, item = item.name);
                let risk = Risk::Impossible(tr!("PostgreSQL cannot remove a value from a type"));
                self.add(title, risk, Change::DropEnum(item.name.clone()));
            }
        }
    }

    // Relations

    fn remove_relations(&mut self, now: &Design, wanted: &Design, schemas: &HashSet<String>) {
        for relation in &now.relations {
            let is_kept = wanted.relations.iter().any(|kept| has_same_ends(kept, relation));
            // Goes with its table.
            let has_tables =
                [&relation.from, &relation.to].iter().all(|end| wanted.table(&end.table).is_some());
            if is_kept || !has_tables || !schemas.contains(&relation.from.table.schema) {
                continue;
            }
            let risk = Risk::LosesData(tr!("The server no longer checks these rows"));
            let title = tr!("Remove the relation %{relation}", relation = describe(relation));
            let risk = self.unless_sqlite(risk);
            self.add(title, risk, Change::DropRelation(relation.clone()));
        }
    }

    fn add_relations(&mut self, now: &Design, wanted: &Design) {
        for relation in &wanted.relations {
            let title = describe(relation);
            match now.relations.iter().find(|old| has_same_ends(old, relation)) {
                Some(old) => {
                    let dialect = self.dialect;
                    let effects = |relation: &Relation| {
                        (effect(relation.on_delete, dialect), effect(relation.on_update, dialect))
                    };
                    if effects(old) != effects(relation) {
                        let change = Change::ChangeRelation { old: old.clone(), new: relation.clone() };
                        let risk = self.unless_sqlite(Risk::None);
                        self.add(
                            tr!("Change what happens on delete or update: %{title}", title),
                            risk,
                            change,
                        );
                    }
                }
                None => {
                    // SQLite made it together with the table.
                    let is_in_new_table = now.table(&relation.from.table).is_none();
                    if self.dialect == Dialect::Sqlite && is_in_new_table {
                        continue;
                    }
                    let risk = if is_in_new_table {
                        Risk::None
                    } else {
                        Risk::MayFail(tr!("Fails if a row points to nothing"))
                    };
                    let risk = self.unless_sqlite(risk);
                    self.add(
                        tr!("Add the relation %{title}", title),
                        risk,
                        Change::AddRelation(relation.clone()),
                    );
                }
            }
        }
    }

    // Tables that exist

    fn remove_indexes_and_checks(&mut self, old: &Table, new: &Table) {
        for index in &old.indexes {
            let is_kept = new.indexes.iter().any(|kept| is_same_index(kept, index));
            let uses_gone_column = index
                .parts
                .iter()
                .any(|part| matches!(&part.value, IndexValue::Column(name) if new.column(name).is_none()));
            // MySQL makes one for every foreign key and needs it.
            let columns: Vec<_> = index
                .parts
                .iter()
                .filter_map(|part| match &part.value {
                    IndexValue::Column(column) => Some(column.clone()),
                    IndexValue::Expression(_) => None,
                })
                .collect();
            let serves_relation = self.dialect.is_mysql()
                && !index.is_unique
                && self
                    .now
                    .relations
                    .iter()
                    .any(|one| one.from.table == old.name && one.from.columns == columns);
            if is_kept || uses_gone_column || serves_relation {
                continue;
            }
            let reason = if index.is_unique {
                tr!("Two rows can be the same after this")
            } else {
                tr!("Queries can get slower")
            };
            // It belongs to UNIQUE inside the table there.
            let is_part_of_table = self.dialect == Dialect::Sqlite && index.name.is_none();
            let risk = Risk::LosesData(reason);
            let risk = if is_part_of_table { self.unless_sqlite(risk) } else { risk };
            let title = tr!("Drop the %{index}", index = describe_index(&old.name, index));
            let change = Change::DropIndex { table: old.name.clone(), index: index.clone() };
            self.add(title, risk, change);
        }
        for check in &old.checks {
            if !new.checks.iter().any(|kept| is_same_check(&old.name, kept, check)) {
                let title = tr!(
                    "Remove the check %{expression} from %{old}",
                    expression = check.expression,
                    old = old.name
                );
                let risk = self.unless_sqlite(Risk::LosesData(tr!("The server no longer checks new rows")));
                self.add(title, risk, Change::DropCheck { table: old.name.clone(), check: check.clone() });
            }
        }
    }

    fn add_indexes_and_checks(&mut self, old: &Table, new: &Table) {
        if old.primary_key != new.primary_key {
            let columns = new.primary_key.join(", ");
            let (title, risk) = if old.primary_key.is_empty() {
                let risk = Risk::MayFail(tr!("Fails if two rows have the same key"));
                (tr!("Make %{columns} the primary key of %{new}", columns, new = new.name), risk)
            } else if columns.is_empty() {
                let risk = Risk::LosesData(tr!("Rows can no longer be told apart"));
                (tr!("Remove the primary key of %{new}", new = new.name), risk)
            } else {
                let risk = Risk::LosesData(tr!("The old key no longer holds"));
                (tr!("Change the primary key of %{new} to %{columns}", new = new.name, columns), risk)
            };
            let risk = self.unless_sqlite(risk);
            let change = Change::SetPrimaryKey { table: new.name.clone(), columns: new.primary_key.clone() };
            self.add(title, risk, change);
        }
        for index in
            new.indexes.iter().filter(|index| !old.indexes.iter().any(|kept| is_same_index(kept, index)))
        {
            let risk = if index.is_unique {
                Risk::MayFail(tr!("Fails if two rows have the same value"))
            } else {
                Risk::None
            };
            let title = tr!("Create a %{index}", index = describe_index(&new.name, index));
            self.add(title, risk, Change::AddIndex { table: new.name.clone(), index: index.clone() });
        }
        // SQLite does not say which checks it has.
        let says_checks = self.dialect != Dialect::Sqlite;
        for check in new.checks.iter().filter(|_| says_checks) {
            if !old.checks.iter().any(|kept| is_same_check(&old.name, kept, check)) {
                let title =
                    tr!("Check %{expression} in %{new}", expression = check.expression, new = new.name);
                let risk = self.unless_sqlite(Risk::MayFail(tr!("Fails if a row breaks it")));
                self.add(title, risk, Change::AddCheck { table: new.name.clone(), check: check.clone() });
            }
        }
    }

    fn add_columns(&mut self, old: &Table, new: &Table) {
        for column in new.columns.iter().filter(|column| old.column(&column.name).is_none()) {
            let has_value = column.default.is_some() || column.increments;
            let is_expression = matches!(column.default, Some(DefaultValue::Expression(_)));
            let risk = match self.dialect {
                Dialect::Sqlite if (column.is_required && !has_value) || is_expression => Risk::Impossible(
                    tr!("SQLite adds a column only if it can be empty or has a fixed default"),
                ),
                Dialect::MySql | Dialect::MariaDb if column.is_required && !has_value => {
                    Risk::MayFail(tr!("Rows that exist get 0 or an empty text"))
                }
                _ if column.is_required && !has_value => {
                    Risk::MayFail(tr!("Fails if the table has rows, because there is no default"))
                }
                _ => Risk::None,
            };
            let title = tr!("Add column %{new}.%{column}", new = new.name, column = column.name);
            self.add(title, risk, Change::AddColumn { table: new.name.clone(), column: column.clone() });
        }
    }

    fn change_columns(&mut self, old: &Table, new: &Table) {
        if old.note != new.note && self.dialect != Dialect::Sqlite {
            let change = Change::SetTableNote { table: new.name.clone(), note: new.note.clone() };
            self.add(tr!("Change the note of %{new}", new = new.name), Risk::None, change);
        }
        for column in &new.columns {
            if let Some(before) = old.column(&column.name) {
                self.change_column(&new.name, before, column);
            }
        }
    }

    fn change_column(&mut self, table: &Name, old: &Column, new: &Column) {
        let (table, column) = (table.clone(), new.name.clone());
        let place = format!("{table}.{column}");
        if old.data_type != new.data_type && !(self.dialect == Dialect::Sqlite && new.increments) {
            let risk = if keeps_every_value(&old.data_type, &new.data_type) {
                Risk::None
            } else {
                Risk::LosesData(tr!("Values that do not fit are cut or stop the change"))
            };
            let risk = self.unless_sqlite(risk);
            let title =
                tr!("Change %{place} from %{from} to %{to}", place, from = old.data_type, to = new.data_type);
            let data_type = new.data_type.clone();
            self.add(
                title,
                risk,
                Change::SetType { table: table.clone(), column: column.clone(), data_type },
            );
        }
        if old.increments != new.increments {
            let title = if new.increments {
                tr!("Count up in %{place}", place)
            } else {
                tr!("Stop counting up in %{place}", place)
            };
            let change = Change::SetIncrements {
                table: table.clone(),
                column: column.clone(),
                increments: new.increments,
            };
            let risk = self.unless_sqlite(Risk::None);
            self.add(title, risk, change);
        } else if !new.increments && !is_same_default(old.default.as_ref(), new.default.as_ref()) {
            let title = if new.default.is_some() {
                tr!("Change the default of %{place}", place)
            } else {
                tr!("Remove the default of %{place}", place)
            };
            let default = new.default.clone();
            let change = Change::SetDefault { table: table.clone(), column: column.clone(), default };
            let risk = self.unless_sqlite(Risk::None);
            self.add(title, risk, change);
        }
        if old.is_required != new.is_required {
            let (title, risk) = if new.is_required {
                let risk = Risk::LosesData(tr!("Rows without a value stop this or get another value"));
                (tr!("Require a value in %{place}", place), risk)
            } else {
                (tr!("Allow %{place} to be empty", place), Risk::None)
            };
            let is_required = new.is_required;
            let risk = self.unless_sqlite(risk);
            let change = Change::SetRequired { table: table.clone(), column: column.clone(), is_required };
            self.add(title, risk, change);
        }
        if old.note != new.note && self.dialect != Dialect::Sqlite {
            let change = Change::SetColumnNote { table, column, note: new.note.clone() };
            self.add(tr!("Change the note of %{place}", place), Risk::None, change);
        }
    }

    fn drop_columns(&mut self, old: &Table, new: &Table) {
        for column in old.columns.iter().filter(|column| new.column(&column.name).is_none()) {
            let uses = |end: &End| end.table == old.name && end.columns.contains(&column.name);
            let links: Vec<_> = self
                .now
                .relations
                .iter()
                .filter(|one| uses(&one.from) || uses(&one.to))
                .map(describe)
                .collect();
            let mut reason = tr!("Its values are deleted");
            for link in &links {
                reason.push_str(&tr!(". Also removes the relation %{link}", link));
            }
            for index in old.indexes.iter().filter(|index| index_uses(index, &column.name)) {
                reason
                    .push_str(&tr!(". Also removes the %{index}", index = describe_index(&old.name, index)));
            }
            let is_held = !links.is_empty()
                || old.primary_key.contains(&column.name)
                || old.indexes.iter().any(|index| index.name.is_none() && index_uses(index, &column.name));
            let risk = Risk::LosesData(reason);
            let risk = if is_held { self.unless_sqlite(risk) } else { risk };
            let title = tr!("Drop column %{old}.%{column}", old = old.name, column = column.name);
            let change = Change::DropColumn { table: old.name.clone(), column: column.name.clone() };
            self.add(title, risk, change);
        }
    }
}

fn index_uses(index: &Index, column: &str) -> bool {
    index.parts.iter().any(|part| matches!(&part.value, IndexValue::Column(name) if name == column))
}

/// The share of columns that both have, by name and type.
fn table_likeness(a: &Table, b: &Table) -> f32 {
    let is_shared =
        |column: &&Column| b.column(&column.name).is_some_and(|other| other.data_type == column.data_type);
    let shared = a.columns.iter().filter(is_shared).count();
    shared as f32 / a.columns.len().max(b.columns.len()).max(1) as f32
}

/// 1 for the same letters in the same order, 0 for nothing in common. Counts pairs of letters.
fn name_likeness(a: &str, b: &str) -> f32 {
    let pairs = |text: &str| -> Vec<(char, char)> {
        let letters: Vec<_> = text.to_lowercase().chars().filter(|next| next.is_alphanumeric()).collect();
        letters.iter().copied().zip(letters.iter().copied().skip(1)).collect()
    };
    let (a, mut b) = (pairs(a), pairs(b));
    let total = a.len() + b.len();
    let mut shared = 0;
    for pair in a {
        if let Some(at) = b.iter().position(|other| *other == pair) {
            b.swap_remove(at);
            shared += 2;
        }
    }
    if total == 0 { 0. } else { shared as f32 / total as f32 }
}

fn apply_rename(design: &mut Design, rename: &Rename) {
    match rename {
        Rename::Table { from, to } => {
            for table in design.tables.iter_mut().filter(|table| table.name == *from) {
                table.name = to.clone();
            }
            for end in design.relations.iter_mut().flat_map(|relation| [&mut relation.from, &mut relation.to])
            {
                if end.table == *from {
                    end.table = to.clone();
                }
            }
        }
        Rename::Column { table: owner, from, to } => {
            let rename = |name: &mut String| {
                if name == from {
                    name.clone_from(to);
                }
            };
            for table in design.tables.iter_mut().filter(|table| table.name == *owner) {
                table.columns.iter_mut().for_each(|column| rename(&mut column.name));
                table.primary_key.iter_mut().for_each(rename);
                table.checks.iter_mut().for_each(|check| rename_in(&mut check.expression, from, to));
                for part in table.indexes.iter_mut().flat_map(|index| &mut index.parts) {
                    match &mut part.value {
                        IndexValue::Column(column) => rename(column),
                        IndexValue::Expression(expression) => rename_in(expression, from, to),
                    }
                }
            }
            for end in design.relations.iter_mut().flat_map(|relation| [&mut relation.from, &mut relation.to])
            {
                if end.table == *owner {
                    end.columns.iter_mut().for_each(rename);
                }
            }
        }
    }
}

/// Whole words only.
fn rename_in(expression: &mut String, from: &str, to: &str) {
    let is_name_part = |next: char| next.is_alphanumeric() || next == '_';
    let mut renamed = String::new();
    let mut rest = expression.as_str();
    while let Some(at) = rest.find(from) {
        let (before, after) = (&rest[..at], &rest[at + from.len()..]);
        let is_whole = !before.ends_with(is_name_part) && !after.starts_with(is_name_part);
        renamed.push_str(before);
        renamed.push_str(if is_whole { to } else { from });
        rest = after;
    }
    *expression = renamed + rest;
}

// From steps to SQL

impl Step {
    /// Ticked before the person has touched it.
    pub fn is_chosen_at_first(&self) -> bool {
        matches!(self.risk, Risk::None | Risk::MayFail(_))
    }

    pub fn is_possible(&self) -> bool {
        !matches!(self.risk, Risk::Impossible(_))
    }
}

impl Difference {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty() && self.questions.is_empty()
    }

    /// The statements of the chosen steps, in order. What a step writes depends on the ones before it.
    pub fn sql(&self, is_chosen: &[bool]) -> Result<Vec<String>> {
        let mut writer = Writer { state: self.live.clone(), dialect: self.dialect, statements: Vec::new() };
        for (step, _) in
            self.steps.iter().zip(is_chosen).filter(|(step, chosen)| **chosen && step.is_possible())
        {
            writer.apply(&step.change)?;
        }
        Ok(writer.statements)
    }

    /// Queries that find out whether a column that is to be required has empty rows: the step, the query, which
    /// returns a row if so.
    pub fn empty_value_queries(&self) -> Vec<(usize, String)> {
        let mut queries = Vec::new();
        for (position, step) in self.steps.iter().enumerate() {
            let Change::SetRequired { table, column, is_required: true } = &step.change else { continue };
            if !step.is_possible() {
                continue;
            }
            // The database still has the old names.
            let (mut table, mut column) = (table.clone(), column.clone());
            for step in self.steps.iter().rev() {
                match &step.change {
                    Change::Rename(Rename::Column { table: owner, from, to })
                        if *owner == table && *to == column =>
                    {
                        column.clone_from(from);
                    }
                    Change::Rename(Rename::Table { from, to }) if *to == table => table = from.clone(),
                    _ => {}
                }
            }
            let (table, column) = (self.dialect.name(&table), self.dialect.quote(&column));
            queries.push((position, format!("SELECT 1 FROM {table} WHERE {column} IS NULL LIMIT 1")));
        }
        queries
    }

    /// What a query of `empty_value_queries` found.
    pub fn found_empty_values(&mut self, step: usize, are_there: bool) {
        self.steps[step].risk = if are_there {
            Risk::LosesData(tr!("There are rows without a value: they stop this or get another value"))
        } else {
            Risk::None
        };
    }
}

/// Writes statements and keeps what the database looks like after them, because MySQL wants a whole column
/// where others take one change.
struct Writer {
    state: Design,
    dialect: Dialect,
    statements: Vec<String>,
}

impl Writer {
    fn push(&mut self, statement: impl Into<String>) {
        self.statements.push(statement.into());
    }

    fn table(&mut self, name: &Name) -> Result<&mut Table> {
        match self.state.tables.iter_mut().find(|table| table.name == *name) {
            Some(table) => Ok(table),
            None => bail!(said!("There is no table called %{name}", name)),
        }
    }

    /// Changes the column in the state, then writes it the way this engine wants it.
    fn change_column(
        &mut self,
        table: &Name,
        column: &str,
        postgres: impl FnOnce(&Column, &str) -> Result<Vec<String>>,
        change: impl FnOnce(&mut Column),
    ) -> Result<()> {
        let dialect = self.dialect;
        let owner = self.table(table)?;
        let is_only_key = owner.primary_key == [column];
        let Some(found) = owner.columns.iter_mut().find(|one| one.name == column) else {
            bail!(said!("%{table} has no column called %{column}", table, column));
        };
        let before = found.clone();
        change(found);
        let after = found.clone();
        let alter = format!("ALTER TABLE {}", dialect.name(table));
        if dialect.is_mysql() {
            let definition = dialect.column_definition(&after, is_only_key)?;
            self.push(format!("{alter} MODIFY COLUMN {} {definition}", dialect.quote(column)));
            return Ok(());
        }
        let start = format!("{alter} ALTER COLUMN {}", dialect.quote(column));
        for ending in postgres(&before, &dialect.quote(column))? {
            self.push(format!("{start} {ending}"));
        }
        Ok(())
    }

    fn apply(&mut self, change: &Change) -> Result<()> {
        let dialect = self.dialect;
        match change {
            Change::CreateSchema(schema) => {
                if dialect == Dialect::Sqlite {
                    bail!(said!("SQLite has no schemas, so %{schema} cannot be made", schema));
                }
                self.push(format!("CREATE SCHEMA {}", dialect.quote(schema)));
            }
            Change::CreateEnum(item) => {
                self.push(dialect.create_enum(item));
            }
            Change::AddEnumValue { item, value, after } => {
                let place = match after {
                    Some(after) => format!(" AFTER {}", dialect.literal(after)),
                    None => String::new(),
                };
                let (item, value) = (dialect.name(item), dialect.literal(value));
                self.push(format!("ALTER TYPE {item} ADD VALUE {value}{place}"));
            }
            Change::Rename(rename) => {
                apply_rename(&mut self.state, rename);
                self.push(match rename {
                    Rename::Table { from, to } if dialect.is_mysql() => {
                        format!("ALTER TABLE {} RENAME TO {}", dialect.name(from), dialect.name(to))
                    }
                    Rename::Table { from, to } => {
                        format!("ALTER TABLE {} RENAME TO {}", dialect.name(from), dialect.quote(&to.name))
                    }
                    Rename::Column { table, from, to } => format!(
                        "ALTER TABLE {} RENAME COLUMN {} TO {}",
                        dialect.name(table),
                        dialect.quote(from),
                        dialect.quote(to)
                    ),
                });
            }
            Change::CreateTable { table, relations } => {
                let statements = dialect.create_table(table, relations)?;
                self.statements.extend(statements);
                self.state.tables.push(table.clone());
            }
            Change::DropTable(name) => {
                self.drop_relations(|one| {
                    one.from.table != one.to.table && (one.from.table == *name || one.to.table == *name)
                })?;
                self.state.tables.retain(|table| table.name != *name);
                self.push(format!("DROP TABLE {}", dialect.name(name)));
            }
            Change::DropEnum(name) => self.push(format!("DROP TYPE {}", dialect.name(name))),
            Change::AddColumn { table, column } => {
                let definition = dialect.column_definition(column, false)?;
                let name = dialect.quote(&column.name);
                let place = dialect.name(table);
                // MySQL counts up only in a key, and the key comes later.
                let definition = definition.replace(" AUTO_INCREMENT", " AUTO_INCREMENT UNIQUE");
                self.push(format!("ALTER TABLE {place} ADD COLUMN {name} {definition}"));
                if dialect == Dialect::Postgres && column.note.is_some() {
                    self.push(dialect.note_on_column(table, &column.name, column.note.as_deref()));
                }
                self.table(table)?.columns.push(column.clone());
            }
            Change::DropColumn { table, column } => self.drop_column(table, column)?,
            Change::SetType { table, column, data_type } => {
                let to = data_type.clone();
                let postgres = |before: &Column, name: &str| {
                    // Checks the type, as it does for a new column.
                    let plain = Column { data_type: to.clone(), ..Column::default() };
                    let to = dialect.column_definition(&plain, false)?;
                    let mut endings = Vec::new();
                    // A default of the old type can stop the change.
                    if before.default.is_some() {
                        endings.push("DROP DEFAULT".to_owned());
                    }
                    endings.push(format!("TYPE {to} USING {name}::{to}"));
                    if let Some(default) = &before.default {
                        endings.push(format!("SET DEFAULT {}", dialect.default_value(default)?));
                    }
                    Ok(endings)
                };
                self.change_column(table, column, postgres, |column| column.data_type.clone_from(data_type))?;
            }
            Change::SetRequired { table, column, is_required } => {
                let ending = if *is_required { "SET NOT NULL" } else { "DROP NOT NULL" };
                let postgres = |_: &Column, _: &str| Ok(vec![ending.to_owned()]);
                self.change_column(table, column, postgres, |column| column.is_required = *is_required)?;
            }
            Change::SetDefault { table, column, default } => {
                let postgres = |_: &Column, _: &str| {
                    Ok(vec![match default {
                        Some(default) => format!("SET DEFAULT {}", dialect.default_value(default)?),
                        None => "DROP DEFAULT".to_owned(),
                    }])
                };
                self.change_column(table, column, postgres, |column| column.default.clone_from(default))?;
            }
            Change::SetIncrements { table, column, increments } => {
                self.set_increments(table, column, *increments)?
            }
            Change::SetTableNote { table, note } => {
                self.push(dialect.note_on_table(table, note.as_deref()));
            }
            Change::SetColumnNote { table, column, note } if dialect.is_mysql() => {
                let nothing = |_: &Column, _: &str| Ok(Vec::new());
                self.change_column(table, column, nothing, |column| column.note.clone_from(note))?;
            }
            Change::SetColumnNote { table, column, note } => {
                self.push(dialect.note_on_column(table, column, note.as_deref()));
            }
            Change::SetPrimaryKey { table, columns } => self.set_primary_key(table, columns)?,
            Change::AddIndex { table, index } => {
                let owner = self.table(table)?.clone();
                self.push(dialect.create_index(&owner, index)?);
            }
            Change::DropIndex { table, index } => self.drop_index(table, index)?,
            Change::AddCheck { table, check } => self.push(dialect.add_check(table, check)?),
            Change::DropCheck { table, check } => {
                let name = dialect.quote(&check_name(table, check));
                self.push(format!("ALTER TABLE {} DROP CONSTRAINT {name}", dialect.name(table)));
            }
            Change::AddRelation(relation) => self.push(dialect.add_relation(relation)),
            Change::DropRelation(relation) => self.drop_relations(|one| has_same_ends(one, relation))?,
            Change::ChangeRelation { old, new } => {
                self.drop_relations(|one| has_same_ends(one, old))?;
                let name = new.name.clone().or_else(|| old.name.clone());
                self.push(dialect.add_relation(&Relation { name, ..new.clone() }));
            }
        }
        Ok(())
    }

    fn drop_relations(&mut self, is_dropped: impl Fn(&Relation) -> bool) -> Result<()> {
        let (dropped, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.state.relations).into_iter().partition(|relation| is_dropped(relation));
        self.state.relations = kept;
        if self.dialect == Dialect::Sqlite {
            // They live inside the table that is dropped, or are never dropped.
            return Ok(());
        }
        let word = if self.dialect.is_mysql() { "FOREIGN KEY" } else { "CONSTRAINT" };
        for relation in dropped {
            let Some(name) = &relation.name else {
                bail!(said!("The relation %{relation} has no name", relation = describe(&relation)))
            };
            let table = self.dialect.name(&relation.from.table);
            self.push(format!("ALTER TABLE {table} DROP {word} {}", self.dialect.quote(name)));
        }
        Ok(())
    }

    fn drop_column(&mut self, table: &Name, column: &str) -> Result<()> {
        let uses = |end: &End| end.table == *table && end.columns.iter().any(|one| one == column);
        self.drop_relations(|one| uses(&one.from) || uses(&one.to))?;
        let indexes = self.table(table)?.indexes.clone();
        for index in indexes.iter().filter(|index| index_uses(index, column)) {
            self.drop_index(table, index)?;
        }
        self.table(table)?.columns.retain(|one| one.name != column);
        let (table, column) = (self.dialect.name(table), self.dialect.quote(column));
        self.push(format!("ALTER TABLE {table} DROP COLUMN {column}"));
        Ok(())
    }

    fn drop_index(&mut self, table: &Name, index: &Index) -> Result<()> {
        let owner = self.table(table)?;
        owner.indexes.retain(|one| !is_same_index(one, index));
        let Some(name) = &index.name else {
            bail!(said!("The %{index} has no name", index = describe_index(table, index)))
        };
        let quoted = self.dialect.quote(name);
        let table_name = self.dialect.name(table);
        match self.dialect {
            Dialect::MySql | Dialect::MariaDb => self.push(format!("DROP INDEX {quoted} ON {table_name}")),
            Dialect::Postgres if index.is_unique => {
                // Made as a constraint or as an index, which cannot be dropped the same way.
                self.push(format!("ALTER TABLE {table_name} DROP CONSTRAINT IF EXISTS {quoted}"));
                let name = Name { schema: table.schema.clone(), name: name.clone() };
                self.push(format!("DROP INDEX IF EXISTS {}", self.dialect.name(&name)));
            }
            _ => {
                let name = Name { schema: table.schema.clone(), name: name.clone() };
                self.push(format!("DROP INDEX {}", self.dialect.name(&name)));
            }
        }
        Ok(())
    }

    fn set_primary_key(&mut self, table: &Name, columns: &[String]) -> Result<()> {
        let dialect = self.dialect;
        let owner = self.table(table)?;
        let had_key = !owner.primary_key.is_empty();
        let old_name = owner.primary_key_name.clone().unwrap_or_else(|| format!("{}_pkey", table.name));
        owner.primary_key = columns.to_vec();
        let alter = format!("ALTER TABLE {}", dialect.name(table));
        if had_key && dialect.is_mysql() {
            self.push(format!("{alter} DROP PRIMARY KEY"));
        } else if had_key {
            self.push(format!("{alter} DROP CONSTRAINT {}", dialect.quote(&old_name)));
        }
        if !columns.is_empty() {
            let columns: Vec<_> = columns.iter().map(|column| dialect.quote(column)).collect();
            self.push(format!("{alter} ADD PRIMARY KEY ({})", columns.join(", ")));
        }
        Ok(())
    }

    fn set_increments(&mut self, table: &Name, column: &str, increments: bool) -> Result<()> {
        let (dialect, place) = (self.dialect, self.dialect.name(table));
        let counter = format!(
            "SELECT setval(pg_get_serial_sequence({}, {}), (SELECT coalesce(max({}), 0) + 1 FROM {place}), false)",
            dialect.literal(&place),
            dialect.literal(column),
            dialect.quote(column),
        );
        let postgres = |before: &Column, _: &str| {
            if !increments {
                return Ok(vec!["DROP IDENTITY IF EXISTS".to_owned(), "DROP DEFAULT".to_owned()]);
            }
            let mut endings = Vec::new();
            if before.default.is_some() {
                endings.push("DROP DEFAULT".to_owned());
            }
            if !before.is_required {
                endings.push("SET NOT NULL".to_owned());
            }
            endings.push("ADD GENERATED BY DEFAULT AS IDENTITY".to_owned());
            Ok(endings)
        };
        let is_postgres = dialect == Dialect::Postgres;
        self.change_column(table, column, postgres, |column| {
            column.increments = increments;
            column.default = None;
        })?;
        if increments && is_postgres {
            // Goes on after the highest value there is.
            self.push(counter);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
