//! Writes a design as DBML.

use std::fmt::Write as _;

use crate::diagram::model::{
    Column, DefaultValue, Design, End, Enum, Group, Index, IndexPart, IndexValue, Name, Relation,
    RelationKind, Table,
};

pub fn write(design: &Design) -> String {
    let mut blocks = Vec::new();
    blocks.extend(project(design));
    blocks.extend(design.enums.iter().map(enumeration));
    blocks.extend(design.tables.iter().map(|table| write_table(table, design)));
    blocks.extend(design.groups.iter().map(group));
    if !design.relations.is_empty() {
        let relations: Vec<_> = design.relations.iter().map(relation).collect();
        blocks.push(relations.join("\n"));
    }
    let mut text = blocks.join("\n\n");
    if !text.is_empty() {
        text.push('\n');
    }
    text
}

fn project(design: &Design) -> Option<String> {
    if design.name.is_none() && design.database_type.is_none() && design.note.is_none() {
        return None;
    }
    let mut text = "Project".to_owned();
    if let Some(name) = &design.name {
        _ = write!(text, " {}", word(name));
    }
    text.push_str(" {\n");
    if let Some(database_type) = &design.database_type {
        _ = writeln!(text, "  database_type: {}", quoted(database_type));
    }
    push_note(&mut text, design.note.as_deref());
    text.push('}');
    Some(text)
}

fn enumeration(item: &Enum) -> String {
    let mut text = format!("Enum {} {{\n", name(&item.name));
    for value in &item.values {
        let settings = value.note.iter().map(|note| format!("note: {}", quoted(note))).collect();
        _ = writeln!(text, "  {}{}", word(&value.name), in_brackets(settings));
    }
    text.push('}');
    text
}

fn group(group: &Group) -> String {
    let settings = group.color.iter().map(|color| format!("color: {color}")).collect();
    let mut text = format!("TableGroup {}{} {{\n", word(&group.name), in_brackets(settings));
    for table in &group.tables {
        _ = writeln!(text, "  {}", name(table));
    }
    push_note(&mut text, group.note.as_deref());
    text.push('}');
    text
}

fn write_table(table: &Table, design: &Design) -> String {
    let mut text = format!("Table {}", name(&table.name));
    if let Some(alias) = &table.alias {
        _ = write!(text, " as {}", word(alias));
    }
    let settings = table.color.iter().map(|color| format!("headercolor: {color}")).collect();
    text.push_str(&in_brackets(settings));
    text.push_str(" {\n");
    for column in &table.columns {
        _ = writeln!(text, "  {}", write_column(column, table, design));
    }
    push_note(&mut text, table.note.as_deref());

    let has_long_key = table.primary_key.len() > 1;
    let listed: Vec<_> = table.indexes.iter().filter(|index| !is_said_by_column(index)).collect();
    if has_long_key || !listed.is_empty() {
        text.push_str("\n  indexes {\n");
        if has_long_key {
            let columns: Vec<_> = table.primary_key.iter().map(|column| word(column)).collect();
            _ = writeln!(text, "    ({}) [pk]", columns.join(", "));
        }
        for index in listed {
            _ = writeln!(text, "    {}", write_index(index));
        }
        text.push_str("  }\n");
    }
    if !table.checks.is_empty() {
        text.push_str("\n  checks {\n");
        for check in &table.checks {
            let settings = check.name.iter().map(|name| format!("name: {}", quoted(name))).collect();
            _ = writeln!(text, "    {}{}", in_backticks(&check.expression), in_brackets(settings));
        }
        text.push_str("  }\n");
    }
    text.push('}');
    text
}

/// A plain unique column says so itself and needs no line under indexes.
fn is_said_by_column(index: &Index) -> bool {
    let is_plain = index.name.is_none() && index.method.is_none() && index.note.is_none();
    is_plain
        && index.is_unique
        && index.only_column().is_some()
        && index.parts.iter().all(|part| !part.is_descending)
}

fn write_column(column: &Column, table: &Table, design: &Design) -> String {
    let mut settings = Vec::new();
    let is_key = table.primary_key == [column.name.as_str()];
    if is_key {
        settings.push("pk".to_owned());
    }
    if column.increments {
        settings.push("increment".to_owned());
    }
    if column.is_required && !table.primary_key.contains(&column.name) {
        settings.push("not null".to_owned());
    }
    let is_unique = |index: &&Index| is_said_by_column(index) && index.only_column() == Some(&column.name);
    if table.indexes.iter().any(|index| is_unique(&index)) {
        settings.push("unique".to_owned());
    }
    if let Some(default) = &column.default {
        let value = match default {
            DefaultValue::Text(text) => quoted(text),
            DefaultValue::Literal(literal) => literal.clone(),
            DefaultValue::Expression(expression) => in_backticks(expression),
        };
        settings.push(format!("default: {value}"));
    }
    if let Some(note) = &column.note {
        settings.push(format!("note: {}", quoted(note)));
    }
    let data_type = match design.enum_of_type(&column.data_type) {
        Some(item) => name(&item.name),
        None => write_type(&column.data_type),
    };
    format!("{} {data_type}{}", word(&column.name), in_brackets(settings))
}

fn write_index(index: &Index) -> String {
    let mut settings = Vec::new();
    if index.is_unique {
        settings.push("unique".to_owned());
    }
    if let Some(name) = &index.name {
        settings.push(format!("name: {}", quoted(name)));
    }
    if let Some(method) = &index.method {
        settings.push(format!("type: {}", word(method)));
    }
    if let Some(note) = &index.note {
        settings.push(format!("note: {}", quoted(note)));
    }
    let parts: Vec<_> = index.parts.iter().map(write_part).collect();
    format!("({}){}", parts.join(", "), in_brackets(settings))
}

/// shortcut: dbdiagram.io does not know doubled backticks, so it cannot open the few expressions of MySQL that have
/// them. Leave out the ones around plain names when somebody needs that.
fn in_backticks(expression: &str) -> String {
    format!("`{}`", expression.replace('`', "``"))
}

fn write_part(part: &IndexPart) -> String {
    let value = match &part.value {
        IndexValue::Column(column) => word(column),
        IndexValue::Expression(expression) => in_backticks(expression),
    };
    if part.is_descending { format!("{value} [desc]") } else { value }
}

/// `Ref: posts.user_id > users.id`
pub fn relation(relation: &Relation) -> String {
    let mut settings = Vec::new();
    if let Some(action) = relation.on_delete {
        settings.push(format!("delete: {}", action.words()));
    }
    if let Some(action) = relation.on_update {
        settings.push(format!("update: {}", action.words()));
    }
    if let Some(color) = &relation.color {
        settings.push(format!("color: {color}"));
    }
    if let Some(note) = &relation.note {
        settings.push(format!("note: {}", quoted(note)));
    }
    if relation.is_inactive {
        settings.push("inactive".to_owned());
    }
    let label = relation.name.as_ref().map(|name| format!(" {}", word(name))).unwrap_or_default();
    // The foreign key of a one to one relation is on the right in DBML.
    let (left, sign, right) = match relation.kind {
        RelationKind::ManyToOne => (&relation.from, ">", &relation.to),
        RelationKind::OneToOne => (&relation.to, "-", &relation.from),
        RelationKind::ManyToMany => (&relation.from, "<>", &relation.to),
    };
    let left_mark = if left.is_optional { "?" } else { "" };
    let right_mark = if right.is_optional { "?" } else { "" };
    let settings = in_brackets(settings);
    format!("Ref{label}: {} {left_mark}{sign}{right_mark} {}{settings}", end(left), end(right))
}

fn end(end: &End) -> String {
    let columns: Vec<_> = end.columns.iter().map(|column| word(column)).collect();
    match columns.as_slice() {
        [column] => format!("{}.{column}", name(&end.table)),
        _ => format!("{}.({})", name(&end.table), columns.join(", ")),
    }
}

fn in_brackets(settings: Vec<String>) -> String {
    if settings.is_empty() { String::new() } else { format!(" [{}]", settings.join(", ")) }
}

fn push_note(text: &mut String, note: Option<&str>) {
    if let Some(note) = note {
        _ = writeln!(text, "  Note: {}", quoted(note));
    }
}

pub fn name(name: &Name) -> String {
    if name.schema.is_empty() {
        word(&name.name)
    } else {
        format!("{}.{}", word(&name.schema), word(&name.name))
    }
}

/// In double quotes unless DBML reads it as one name anyway.
fn word(name: &str) -> String {
    let is_plain = name.chars().all(|part| part.is_alphanumeric() || part == '_')
        && name.contains(|part: char| !part.is_ascii_digit());
    // These start something else inside a table.
    let is_taken = ["note", "indexes", "checks", "records"].contains(&name.to_lowercase().as_str());
    if is_plain && !is_taken { name.to_owned() } else { in_double_quotes(name) }
}

fn in_double_quotes(name: &str) -> String {
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}

fn write_type(data_type: &str) -> String {
    let end_of_name = data_type.find(['(', '[']).unwrap_or(data_type.len());
    let (name, rest) = data_type.split_at(end_of_name);
    let is_plain_name =
        name.split('.').count() <= 2 && name.split('.').all(|part| !part.is_empty() && word(part) == part);
    let arrays = rest.rsplit_once(')').map_or(rest, |(_, arrays)| arrays);
    let is_plain_rest = arrays.chars().all(|next| matches!(next, '[' | ']' | '0'..='9'));
    if is_plain_name && is_plain_rest { data_type.to_owned() } else { in_double_quotes(data_type) }
}

fn quoted(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('\'', "\\'");
    if text.contains('\n') { format!("'''\n{escaped}\n'''") } else { format!("'{escaped}'") }
}
