//! Which rows a change touches, also in other tables, written as conditions that the server answers before it runs.

use anyhow::{Result, bail};

use super::{
    CannotBeKept,
    facts::{self, Action, Reference, TableFacts},
    record::{KeptTable, Kind},
    statement::{Simple, find_table},
};
use crate::db::{
    Engine, Table,
    edit::{self, Change, Dialect, SqlSession},
};

/// Rows of a table that refers to itself have to come back in one statement.
pub(super) const MAX_CHAINED_ROWS: u64 = 500;

pub struct Plan {
    /// Parents before the tables that refer to them.
    pub tables: Vec<TableFacts>,
    /// The table that the person changes.
    pub root: usize,
    pub effects: Vec<Effect>,
}

/// Rows whose old state is needed.
pub struct Effect {
    pub table: usize,
    pub kind: Kind,
    /// About the table under the name `t`.
    pub condition: String,
    /// The rows that the statement itself hits, not the ones that go with them.
    pub is_own: bool,
}

impl Plan {
    /// A row that also loses its parent can only get its old values back after the parent.
    pub fn kind_of_own_updates(&self) -> Kind {
        let is_also_updated =
            self.effects.iter().any(|effect| effect.table == self.root && effect.kind == Kind::AlsoUpdated);
        if is_also_updated { Kind::AlsoUpdated } else { Kind::Updated }
    }

    pub fn refuse_long_chains(&self, effect: &Effect, rows: u64) -> Result<()> {
        let table = &self.tables[effect.table];
        if table.refers_to_itself && rows > MAX_CHAINED_ROWS {
            bail!(CannotBeKept::because(tr!(
                "Rows of %{kept} refer to each other, and %{rows} are too many to bring back in one step.",
                kept = table.kept.name,
                rows
            )));
        }
        Ok(())
    }

    /// What the person has to know although the change can be undone.
    pub fn notes(&self) -> Vec<String> {
        let with_triggers = self.tables.iter().filter(|table| table.has_triggers);
        let names: Vec<&str> = with_triggers.map(|table| table.kept.name.as_str()).collect();
        if names.is_empty() {
            return Vec::new();
        }
        vec![counted!(
            names.len(),
            "%{names} has triggers. What they do elsewhere does not come back.",
            "%{names} have triggers. What they do elsewhere does not come back.",
            names = names.join(", "),
        )]
    }
}

pub async fn of_statement(session: &mut impl SqlSession, statement: &Simple) -> Result<Plan> {
    if session.dialect().engine() == Engine::Postgres && statement.condition.is_some() {
        refuse_own_operators(session).await?;
    }
    let (schema, name) = find_table(session, &statement.written_table).await?;
    let root = facts::read(session, &schema, &name).await?;
    let condition = match &statement.condition {
        None => "1 = 1".into(),
        // Here the table is called `t`, so its own name only works one level deeper.
        Some(condition) if statement.has_qualified_names => {
            let dialect = session.dialect();
            let own_names =
                root.kept.key.iter().map(|index| dialect.identifier(&root.kept.columns[*index].name));
            format!(
                "({}) IN (SELECT {} FROM {} WHERE ({condition}\n))",
                key_columns(dialect, &root.kept),
                own_names.collect::<Vec<_>>().join(", "),
                statement.written_table
            )
        }
        Some(condition) => condition.clone(),
    };
    if statement.is_truncate {
        // The server refuses it when other tables refer to this one, so no other rows go with it.
        let own = Effect { table: 0, kind: Kind::Deleted, condition, is_own: true };
        return Ok(Plan { tables: vec![root], root: 0, effects: vec![own] });
    }
    let Some(changed) = &statement.changed_columns else {
        return of_deletion(session, root, condition).await;
    };
    let changed = changed.iter().map(|name| real_column(session.dialect().engine(), &root.kept, name));
    let changed = changed.collect::<Result<Vec<_>>>()?;
    let key: Vec<&str> = root.kept.key.iter().map(|index| root.kept.columns[*index].name.as_str()).collect();
    if let Some(column) = changed.iter().find(|column| key.contains(&column.as_str())) {
        bail!(CannotBeKept::because(tr!("It changes the key %{column}, which names the rows.", column)));
    }
    refuse_acting_references(&root, &changed)?;
    let own = Effect { table: 0, kind: Kind::Updated, condition, is_own: true };
    Ok(Plan { tables: vec![root], root: 0, effects: vec![own] })
}

pub async fn of_changes(session: &mut impl SqlSession, table: &Table, changes: &[Change]) -> Result<Plan> {
    let root = facts::read(session, &table.relation.schema, &table.relation.name).await?;
    let mut deleted = Vec::new();
    for change in changes {
        match change {
            Change::Delete { row } => {
                deleted.push(format!("({})", edit::key_condition(session.dialect(), table, &row.key)?));
            }
            Change::Update { cells, .. } => {
                let names: Vec<String> =
                    cells.iter().map(|cell| table.columns[cell.column].name.clone()).collect();
                refuse_acting_references(&root, &names)?;
            }
            Change::Insert { .. } => {}
        }
    }
    if deleted.is_empty() {
        return Ok(Plan { tables: vec![root], root: 0, effects: vec![] });
    }
    let plan = of_deletion(session, root, deleted.join(" OR ")).await?;
    for effect in plan.effects.iter().filter(|effect| effect.kind == Kind::Deleted) {
        // A row that is changed here and goes with a deleted one would be kept twice.
        let has_updates = changes.iter().any(|change| matches!(change, Change::Update { .. }));
        if effect.table == plan.root && !effect.is_own && has_updates {
            bail!(CannotBeKept::because(tr!("It changes and deletes rows that refer to each other.")));
        }
    }
    Ok(plan)
}

/// An operator or a conversion that somebody wrote here can do anything, and the statement does not show that it is a
/// function. Those of extensions are fine.
async fn refuse_own_operators(session: &mut impl SqlSession) -> Result<()> {
    let own = session
        .rows(
            "SELECT 1 FROM pg_operator o WHERE o.oid >= 16384 AND NOT EXISTS (SELECT 1 FROM pg_depend d
                 WHERE d.classid = 'pg_operator'::regclass AND d.objid = o.oid AND d.deptype = 'e')
             UNION ALL
             SELECT 1 FROM pg_cast c WHERE c.oid >= 16384 AND c.castfunc <> 0 AND NOT EXISTS (SELECT 1 FROM pg_depend d
                 WHERE d.classid = 'pg_cast'::regclass AND d.objid = c.oid AND d.deptype = 'e')
             LIMIT 1",
        )
        .await?;
    if !own.is_empty() {
        let reason =
            tr!("This database has operators or conversions of its own, which can do more than Swale sees.");
        bail!(CannotBeKept::because(reason));
    }
    Ok(())
}

/// The name of a column as the server has it, from how a statement writes it.
fn real_column(engine: Engine, kept: &KeptTable, written: &str) -> Result<String> {
    // PostgreSQL makes a name without quotes small, and the reader of statements gives it in capitals.
    let same = |name: &&str| match engine {
        Engine::Postgres => *name == written || name.to_uppercase() == written,
        _ => name.eq_ignore_ascii_case(written),
    };
    let names: Vec<&str> = kept.columns.iter().map(|column| column.name.as_str()).filter(same).collect();
    match names.as_slice() {
        [name] => Ok((*name).to_owned()),
        _ => bail!(CannotBeKept::because(tr!("Swale cannot tell which column %{written} is.", written))),
    }
}

/// Rows of other tables would change with these columns, and nothing here keeps them.
fn refuse_acting_references(table: &TableFacts, changed: &[String]) -> Result<()> {
    let acts = |reference: &&Reference| {
        reference.on_update != Action::Refuse
            && reference.parent_columns.iter().any(|column| changed.contains(column))
    };
    if let Some(reference) = table.referenced_by.iter().find(acts) {
        bail!(CannotBeKept::because(tr!(
            "Rows of %{table} change together with this column.",
            table = reference.table
        )));
    }
    Ok(())
}

/// Follows ON DELETE to every table whose rows go or change too.
async fn of_deletion(session: &mut impl SqlSession, root: TableFacts, condition: String) -> Result<Plan> {
    let mut tables = vec![root];
    // First the tables that lose rows, which may lead to others.
    let mut next = 0;
    while next < tables.len() {
        for reference in tables[next].referenced_by.clone() {
            if reference.on_delete == Action::Cascade && place_of(&tables, &reference).is_none() {
                tables.push(facts::read(session, &reference.schema, &reference.table).await?);
            }
        }
        next += 1;
    }
    let tables = parents_first(tables)?;
    let losing = tables.len();
    let mut tables = tables;

    let mut conditions: Vec<Vec<String>> = vec![Vec::new(); losing];
    conditions[0].push(condition);
    for parent in 0..losing {
        let of_parent = any_of(&conditions[parent]);
        for reference in tables[parent].referenced_by.clone() {
            if reference.on_delete == Action::Cascade
                && let Some(child) = place_of(&tables, &reference)
            {
                let refers = refers_to(session.dialect(), &tables[parent].kept, &reference, &of_parent);
                conditions[child].push(refers);
            }
        }
    }

    let mut effects = Vec::new();
    for (table, conditions) in conditions.iter().enumerate() {
        effects.push(Effect {
            table,
            kind: Kind::Deleted,
            condition: any_of(conditions),
            is_own: table == 0,
        });
    }
    let mut set: Vec<Vec<String>> = Vec::new();
    for parent in 0..losing {
        for reference in tables[parent].referenced_by.clone() {
            if reference.on_delete != Action::SetOther {
                continue;
            }
            let child = match place_of(&tables, &reference) {
                Some(child) => child,
                None => {
                    tables.push(facts::read(session, &reference.schema, &reference.table).await?);
                    tables.len() - 1
                }
            };
            refuse_acting_references(&tables[child], &reference.columns)?;
            set.resize(tables.len().max(set.len()), Vec::new());
            let of_parent = any_of(&conditions[parent]);
            set[child].push(refers_to(session.dialect(), &tables[parent].kept, &reference, &of_parent));
        }
    }
    for (table, set) in set.iter().enumerate().filter(|(_, set)| !set.is_empty()) {
        let mut condition = format!("({})", any_of(set));
        if let Some(deleted) = conditions.get(table) {
            condition += &format!(" AND ({}\n) IS NOT TRUE", any_of(deleted));
        }
        effects.push(Effect { table, kind: Kind::AlsoUpdated, condition, is_own: false });
    }
    Ok(Plan { tables, root: 0, effects })
}

fn place_of(tables: &[TableFacts], reference: &Reference) -> Option<usize> {
    tables
        .iter()
        .position(|table| table.kept.schema == reference.schema && table.kept.name == reference.table)
}

/// Fails when tables take rows of each other along in a circle, because no single condition names those rows.
fn parents_first(tables: Vec<TableFacts>) -> Result<Vec<TableFacts>> {
    let mut waiting = tables;
    let mut sorted: Vec<TableFacts> = Vec::new();
    while !waiting.is_empty() {
        let has_waiting_parent = |table: &TableFacts| {
            waiting.iter().any(|parent| {
                parent.referenced_by.iter().any(|reference| {
                    reference.on_delete == Action::Cascade
                        && reference.schema == table.kept.schema
                        && reference.table == table.kept.name
                })
            })
        };
        let Some(next) = waiting.iter().position(|table| !has_waiting_parent(table)) else {
            let name = &waiting[0].kept.name;
            bail!(CannotBeKept::because(tr!(
                "Deleting rows of %{name} deletes others in a circle, and Swale cannot tell which.",
                name
            )));
        };
        sorted.push(waiting.remove(next));
    }
    Ok(sorted)
}

fn any_of(conditions: &[String]) -> String {
    match conditions {
        [only] => only.clone(),
        several => several.iter().map(|one| format!("({one}\n)")).collect::<Vec<_>>().join(" OR "),
    }
}

/// The rows of a table that refer to the parent rows of a condition.
pub fn refers_to(
    dialect: &impl Dialect,
    parent: &KeptTable,
    reference: &Reference,
    condition: &str,
) -> String {
    let columns = |names: &[String]| {
        let names = names.iter().map(|name| format!("t.{}", dialect.identifier(name)));
        names.collect::<Vec<_>>().join(", ")
    };
    format!(
        "({}) IN (SELECT {} FROM {} AS t WHERE ({condition}\n))",
        columns(&reference.columns),
        columns(&reference.parent_columns),
        table_name(dialect, parent)
    )
}

pub fn table_name(dialect: &impl Dialect, table: &KeptTable) -> String {
    format!("{}.{}", dialect.identifier(&table.schema), dialect.identifier(&table.name))
}

/// Every column in a form that goes in again without a loss, without a WHERE.
pub fn select_exact(dialect: &impl Dialect, table: &KeptTable) -> String {
    let cells = table.columns.iter().map(|column| dialect.exact_cell(&column.name, column.exact));
    format!("SELECT {} FROM {} AS t", cells.collect::<Vec<_>>().join(", "), table_name(dialect, table))
}

/// Number of rows, bytes of all of them, bytes of the largest.
pub fn measure(dialect: &impl Dialect, table: &KeptTable, condition: &str) -> String {
    let sizes = table.columns.iter().map(|column| {
        let size = dialect.exact_size(&column.name, column.exact);
        format!("coalesce({size}, 0)")
    });
    let size = sizes.collect::<Vec<_>>().join(" + ");
    format!(
        "SELECT count(*), coalesce(sum({size}), 0), coalesce(max({size}), 0) FROM {} AS t WHERE ({condition}\n)",
        table_name(dialect, table)
    )
}

pub fn key_columns(dialect: &impl Dialect, table: &KeptTable) -> String {
    let names = table.key.iter().map(|index| dialect.identifier(&table.columns[*index].name));
    names.map(|name| format!("t.{name}")).collect::<Vec<_>>().join(", ")
}

fn exact_key(dialect: &impl Dialect, table: &KeptTable, key: &[String]) -> Result<Vec<(String, String)>> {
    let columns = table.key.iter().map(|index| &table.columns[*index]);
    let parts = columns.zip(key).map(|(column, value)| {
        let literal = dialect.exact_key(&column.data_type, column.exact, value)?;
        Ok((dialect.identifier(&column.name), literal))
    });
    parts.collect()
}

/// About the table under the name `t`.
pub fn exact_key_condition(dialect: &impl Dialect, table: &KeptTable, key: &[String]) -> Result<String> {
    let parts = exact_key(dialect, table, key)?;
    let parts = parts.into_iter().map(|(name, value)| format!("t.{name} = {value}"));
    Ok(format!("({})", parts.collect::<Vec<_>>().join(" AND ")))
}

/// The same for a statement that changes the table, where it has no other name. Without brackets, because the guard
/// knows a change of single rows by this form.
pub fn own_key_condition(dialect: &impl Dialect, table: &KeptTable, key: &[String]) -> Result<String> {
    let parts = exact_key(dialect, table, key)?;
    let parts = parts.into_iter().map(|(name, value)| format!("{name} = {value}"));
    Ok(parts.collect::<Vec<_>>().join(" AND "))
}

/// The rows behind this key. MySQL does not use the index for the short form.
pub fn after_key(dialect: &impl Dialect, table: &KeptTable, key: &[String]) -> Result<String> {
    let parts = exact_key(dialect, table, key)?;
    if dialect.engine() != Engine::MySql {
        let (names, values): (Vec<_>, Vec<_>) =
            parts.into_iter().map(|(name, value)| (format!("t.{name}"), value)).unzip();
        return Ok(format!("({}) > ({})", names.join(", "), values.join(", ")));
    }
    let mut alternatives = Vec::new();
    let mut same_so_far = String::new();
    for (name, value) in parts {
        alternatives.push(format!("({same_so_far}t.{name} > {value})"));
        same_so_far += &format!("t.{name} = {value} AND ");
    }
    Ok(alternatives.join(" OR "))
}
