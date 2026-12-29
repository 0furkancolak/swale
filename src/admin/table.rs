//! Tables: what a form wants, compared with what is there, as steps that say what they do to a table in use.
//!
//! The statements come from `diagram::changes`, which compares two designs. This adds how much each one blocks.

use anyhow::{Result, bail, ensure};

use super::{Effect, Step};
use crate::{
    db::{Engine, Server},
    diagram::{
        changes::{Answer, Rename, Risk, compare},
        model::{Column, DefaultValue, Design, IndexPart, IndexValue, Name, Relation, Table},
        read::read_database,
        sql::Dialect,
    },
};

/// How indexes of a table in use are built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexBuild {
    /// In one transaction with everything else. Nobody can write meanwhile.
    Blocking,
    /// Slower, and outside of the transaction. Only PostgreSQL makes this difference.
    Concurrent,
}

/// A table as it is and as it should become.
#[derive(Clone, Debug)]
pub struct Edited {
    /// None for a new table.
    pub before: Option<Table>,
    pub before_relations: Vec<Relation>,
    pub after: Table,
    /// The foreign keys of this table.
    pub after_relations: Vec<Relation>,
    /// For each column of `after`, the name it has now. None for a new one.
    pub original_names: Vec<Option<String>>,
}

impl Edited {
    pub fn new(schema: &str) -> Self {
        let id = Column {
            name: "id".into(),
            data_type: "bigint".into(),
            is_required: true,
            increments: true,
            ..Column::default()
        };
        let after = Table {
            name: Name::new(schema, ""),
            columns: vec![id],
            primary_key: vec!["id".into()],
            ..Table::default()
        };
        Self {
            before: None,
            before_relations: Vec::new(),
            after,
            after_relations: Vec::new(),
            original_names: vec![None],
        }
    }

    pub fn is_new(&self) -> bool {
        self.before.is_none()
    }
}

pub async fn dialect(server: &Server) -> Result<Dialect> {
    let (_, is_mariadb) = crate::transfer::tools::version(server).await?;
    Ok(match server.engine() {
        Engine::Postgres => Dialect::Postgres,
        Engine::MySql if is_mariadb => Dialect::MariaDb,
        Engine::MySql => Dialect::MySql,
        other => bail!(said!("Swale cannot change tables of %{other} yet", other = other.label())),
    })
}

/// Reads the table and the foreign keys that leave it.
///
/// shortcut: reads the structure of the whole database for one table, upgrade when opening the form is slow in a
/// database with thousands of tables.
pub async fn read(server: &Server, schema: &str, name: &str) -> Result<Edited> {
    let design = read_database(server).await?.design;
    let name = Name::new(schema, name);
    // The current MySQL database is left out of names.
    let plain = Name::plain(&name.name);
    let Some(table) = design.table(&name).or_else(|| design.table(&plain)).cloned() else {
        bail!(said!("%{name} no longer exists", name))
    };
    let relations: Vec<Relation> =
        design.relations.into_iter().filter(|relation| relation.from.table == table.name).collect();
    Ok(Edited {
        original_names: table.columns.iter().map(|column| Some(column.name.clone())).collect(),
        before: Some(table.clone()),
        before_relations: relations.clone(),
        after: table,
        after_relations: relations,
    })
}

/// A step with what a person should know about it.
#[derive(Clone, Debug)]
pub struct Planned {
    pub steps: Vec<Step>,
    /// Whole sentences: what gets lost and what may fail.
    pub warnings: Vec<String>,
}

pub fn plan(edited: &Edited, dialect: Dialect, index_build: IndexBuild) -> Result<Planned> {
    check(edited)?;
    let after = Design {
        tables: vec![edited.after.clone()],
        relations: edited.after_relations.clone(),
        ..Design::default()
    };
    let before = Design {
        tables: edited.before.iter().cloned().collect(),
        relations: edited.before_relations.clone(),
        ..Design::default()
    };
    // The form knows what became of each column, so nothing is left to guess.
    let mut answers = Vec::new();
    if let Some(table) = &edited.before {
        if table.name != edited.after.name {
            let rename = Rename::Table { from: table.name.clone(), to: edited.after.name.clone() };
            answers.push(Answer { rename, is_same: true });
        }
        for (column, original) in edited.after.columns.iter().zip(&edited.original_names) {
            for old in &table.columns {
                let is_same = original.as_ref() == Some(&old.name);
                if column.name != old.name {
                    let rename = Rename::Column {
                        table: edited.after.name.clone(),
                        from: old.name.clone(),
                        to: column.name.clone(),
                    };
                    answers.push(Answer { rename, is_same });
                }
            }
        }
    }
    let difference = compare(&before, &after, dialect, &answers)?;
    ensure!(
        difference.questions.is_empty(),
        said!("It is not clear which column was renamed. Rename in a step of its own")
    );
    let mut warnings = Vec::new();
    for step in &difference.steps {
        match &step.risk {
            Risk::None => {}
            Risk::MayFail(reason) | Risk::LosesData(reason) => {
                warnings.push(format!("{}: {reason}", step.title))
            }
            // Leaving it out silently would make something else than the form shows.
            Risk::Impossible(reason) => bail!("{}: {reason}", step.title),
        }
    }
    let statements = difference.sql(&vec![true; difference.steps.len()])?;
    // The designs only speak of this table, so its schema looks new. The form offers only schemas that exist.
    let statements = statements.into_iter().filter(|statement| !statement.starts_with("CREATE SCHEMA "));
    let steps = statements.map(|statement| {
        if edited.is_new() { Step::quick(statement) } else { with_effect(statement, dialect, index_build) }
    });
    Ok(Planned { steps: steps.collect(), warnings })
}

fn check(edited: &Edited) -> Result<()> {
    ensure!(!edited.after.name.name.trim().is_empty(), said!("Give the table a name"));
    ensure!(!edited.after.columns.is_empty(), said!("Add at least one column"));
    for (index, column) in edited.after.columns.iter().enumerate() {
        ensure!(!column.name.trim().is_empty(), said!("Column %{index} has no name", index = index + 1));
        ensure!(!column.data_type.trim().is_empty(), said!("%{column} has no type", column = column.name));
        let is_twice = edited.after.columns[..index].iter().any(|earlier| earlier.name == column.name);
        ensure!(!is_twice, said!("Two columns are called %{column}", column = column.name));
    }
    for index in &edited.after.indexes {
        let name = index.name.clone().unwrap_or_else(|| tr!("The new index"));
        ensure!(!index.parts.is_empty(), said!("%{name} has no columns", name));
        for part in &index.parts {
            if let IndexValue::Column(column) = &part.value {
                ensure!(
                    edited.after.column(column).is_some(),
                    said!("%{name} uses %{column}, which is not a column", name, column)
                );
            }
        }
    }
    for relation in &edited.after_relations {
        let to = &relation.to;
        ensure!(!relation.from.columns.is_empty(), said!("A foreign key has no columns"));
        ensure!(!to.table.name.is_empty(), said!("A foreign key does not say which table it points to"));
        ensure!(
            relation.from.columns.len() == to.columns.len(),
            said!("The foreign key to %{table} needs as many columns there as here", table = to.table)
        );
        for column in &relation.from.columns {
            let is_there = edited.after.column(column).is_some();
            ensure!(
                is_there,
                said!(
                    "The foreign key to %{table} uses %{column}, which is not a column",
                    table = to.table,
                    column
                )
            );
        }
    }
    Ok(())
}

/// A default as a person types it: a number, a quoted text, or an expression such as `now()`.
pub fn default_of_text(text: &str) -> Option<DefaultValue> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let inner = text.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\''));
    if let Some(inner) = inner
        && !inner.replace("''", "").contains('\'')
    {
        return Some(DefaultValue::Text(inner.replace("''", "'")));
    }
    let is_word = ["true", "false", "null"].iter().any(|word| text.eq_ignore_ascii_case(word));
    let is_literal = is_word || text.parse::<f64>().is_ok();
    Some(if is_literal { DefaultValue::Literal(text.into()) } else { DefaultValue::Expression(text.into()) })
}

pub fn text_of_default(default: &DefaultValue) -> String {
    match default {
        DefaultValue::Text(text) => format!("'{}'", text.replace('\'', "''")),
        DefaultValue::Literal(text) | DefaultValue::Expression(text) => text.clone(),
    }
}

/// What an index covers, as a person types it: `city, created_at desc, (lower(name))`.
pub fn index_parts_of_text(text: &str) -> Vec<IndexPart> {
    let mut parts = vec![String::new()];
    let mut depth = 0_u32;
    for letter in text.chars() {
        match letter {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(part) = parts.last_mut() {
            part.push(letter);
        }
    }
    let parts = parts.iter().map(|part| part.trim()).filter(|part| !part.is_empty());
    parts.map(index_part).collect()
}

fn index_part(text: &str) -> IndexPart {
    let (value, is_descending) = match text.rsplit_once(char::is_whitespace) {
        Some((value, order)) if order.eq_ignore_ascii_case("desc") => (value.trim(), true),
        Some((value, order)) if order.eq_ignore_ascii_case("asc") => (value.trim(), false),
        _ => (text, false),
    };
    let expression = value.strip_prefix('(').and_then(|rest| rest.strip_suffix(')'));
    let value = match expression {
        Some(expression) => IndexValue::Expression(expression.to_owned()),
        None => IndexValue::Column(value.to_owned()),
    };
    IndexPart { value, is_descending }
}

pub fn text_of_index_parts(parts: &[IndexPart]) -> String {
    let parts = parts.iter().map(|part| {
        let order = if part.is_descending { " desc" } else { "" };
        match &part.value {
            IndexValue::Column(name) => format!("{name}{order}"),
            IndexValue::Expression(expression) => format!("({expression}){order}"),
        }
    });
    parts.collect::<Vec<_>>().join(", ")
}

/// Column names separated by commas.
pub fn names_of_text(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// Reads the statements that `diagram` writes, not any SQL. What it does not know counts as blocking everything.
fn with_effect(statement: String, dialect: Dialect, index_build: IndexBuild) -> Step {
    let upper = statement.to_ascii_uppercase();
    let starts = |words: &str| upper.starts_with(words);
    let has = |words: &str| upper.contains(words);
    let is_index = starts("CREATE INDEX") || starts("CREATE UNIQUE INDEX");
    if dialect == Dialect::Postgres && index_build == IndexBuild::Concurrent {
        for words in ["CREATE UNIQUE INDEX ", "CREATE INDEX ", "DROP INDEX "] {
            if let Some(rest) = statement.strip_prefix(words) {
                return Step::with_effect(format!("{words}CONCURRENTLY {rest}"), Effect::Slow)
                    .outside_transaction();
            }
        }
    }
    let effect = if starts("COMMENT ON") || starts("DROP INDEX") || starts("CREATE TYPE") || has(" RENAME ") {
        Effect::Quick
    } else if is_index {
        if dialect.is_mysql() { Effect::Slow } else { Effect::BlocksWrites }
    } else if has(" FOREIGN KEY ") && has(" ADD ") {
        Effect::BlocksWrites
    } else if has(" DROP CONSTRAINT ")
        || has(" DROP FOREIGN KEY ")
        || has(" DROP DEFAULT")
        || has(" SET DEFAULT ")
    {
        Effect::Quick
    } else if has(" DROP NOT NULL") || (has(" DROP COLUMN ") && !dialect.is_mysql()) {
        Effect::Quick
    } else if has(" ADD COLUMN ") {
        // A value that differs for each row has to be written into each row.
        let is_filled = has("GENERATED ") || has("DEFAULT (") || has("AUTO_INCREMENT") || has("()");
        if is_filled { Effect::Rewrites } else { Effect::Quick }
    } else if has(" TYPE ") || has(" MODIFY ") || has(" CHANGE ") || has(" DROP COLUMN ") {
        Effect::Rewrites
    } else {
        Effect::BlocksEverything
    };
    Step::with_effect(statement, effect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Edited {
        let mut edited = Edited::new("public");
        edited.after.name.name = "orders".into();
        let note = Column { name: "note".into(), data_type: "text".into(), ..Column::default() };
        edited.after.columns.push(note);
        edited.before = Some(edited.after.clone());
        edited.original_names = vec![Some("id".into()), Some("note".into())];
        edited
    }

    fn statements(edited: &Edited, build: IndexBuild) -> Vec<Step> {
        plan(edited, Dialect::Postgres, build).unwrap().steps
    }

    #[test]
    fn typed_text_comes_back_the_same() {
        for text in ["'it''s'", "12.5", "true", "now()", "'a' || 'b'"] {
            assert_eq!(text_of_default(&default_of_text(text).unwrap()), text);
        }
        assert_eq!(default_of_text("'a' || 'b'"), Some(DefaultValue::Expression("'a' || 'b'".into())));
        assert_eq!(default_of_text("  "), None);
        let index = "city, created_at desc, (coalesce(a, b))";
        assert_eq!(index_parts_of_text(index).len(), 3);
        assert_eq!(text_of_index_parts(&index_parts_of_text(index)), index);
    }

    #[test]
    fn an_index_on_no_column_is_found_before_the_server_sees_it() {
        let mut edited = table();
        let parts = index_parts_of_text("gone");
        edited.after.indexes.push(crate::diagram::model::Index { parts, ..Default::default() });
        let error = plan(&edited, Dialect::Postgres, IndexBuild::Blocking).unwrap_err().to_string();
        assert!(error.contains("gone"), "{error}");
    }

    #[test]
    fn a_new_table_does_not_make_its_schema_again() {
        let mut edited = table();
        edited.before = None;
        edited.after.name.schema = "shop".into();
        let steps = statements(&edited, IndexBuild::Blocking);
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(steps[0].statement.starts_with("CREATE TABLE"), "{steps:?}");
    }

    #[test]
    fn a_renamed_column_keeps_its_data() {
        let mut edited = table();
        edited.after.columns[1].name = "remark".into();
        let steps = statements(&edited, IndexBuild::Blocking);
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(steps[0].statement.contains("RENAME COLUMN"), "{steps:?}");
        assert_eq!(steps[0].effect, Effect::Quick);
    }

    #[test]
    fn replacing_a_column_drops_it_and_says_so() {
        let mut edited = table();
        edited.after.columns[1].name = "remark".into();
        edited.original_names[1] = None;
        let planned = plan(&edited, Dialect::Postgres, IndexBuild::Blocking).unwrap();
        let text = super::super::statements(&planned.steps).join("\n");
        assert!(text.contains("DROP COLUMN") && text.contains("ADD COLUMN"), "{text}");
        assert!(!planned.warnings.is_empty());
    }

    #[test]
    fn says_what_blocks_a_table_in_use() {
        let mut edited = table();
        edited.after.columns[1].data_type = "varchar(20)".into();
        edited.after.indexes.push(crate::diagram::model::Index::unique_column("note"));
        let steps = statements(&edited, IndexBuild::Concurrent);
        assert!(steps.iter().any(|step| step.effect == Effect::Rewrites), "{steps:?}");
        let index = steps.iter().find(|step| step.statement.contains("INDEX CONCURRENTLY"));
        assert!(index.is_some_and(|step| step.runs_outside_transaction), "{steps:?}");
        // Nobody uses a new table yet.
        edited.before = None;
        assert!(statements(&edited, IndexBuild::Blocking).iter().all(|step| step.effect == Effect::Quick));
    }

    #[test]
    fn half_a_form_is_an_error() {
        let mut edited = table();
        edited.after.columns[1].name = "id".into();
        assert!(plan(&edited, Dialect::Postgres, IndexBuild::Blocking).is_err());
    }
}
