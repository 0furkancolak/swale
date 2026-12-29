//! What has to be known about a table before a change to it can be promised to be undone: its key, what its triggers
//! may do, and which rows go with others.

use anyhow::{Context as _, Result};

use super::{
    CannotBeKept,
    record::{KeptColumn, KeptTable},
};
use crate::db::{
    Engine, Row,
    edit::{Dialect as _, SqlSession},
};

#[derive(Clone, Debug)]
pub struct TableFacts {
    pub kept: KeptTable,
    pub has_triggers: bool,
    /// The keys of other tables that refer to this one.
    pub referenced_by: Vec<Reference>,
    pub refers_to_itself: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub schema: String,
    pub table: String,
    /// The columns that refer, and the ones they refer to, in the same order.
    pub columns: Vec<String>,
    pub parent_columns: Vec<String>,
    pub on_delete: Action,
    pub on_update: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The server refuses the change.
    Refuse,
    Cascade,
    /// To NULL or to the default.
    SetOther,
}

/// Fails with `CannotBeKept` for a table whose rows cannot be brought back for sure.
pub async fn read(session: &mut impl SqlSession, schema: &str, name: &str) -> Result<TableFacts> {
    let engine = session.dialect().engine();
    let place = Place { engine, schema: quote(engine, schema), name: quote(engine, name) };
    let columns = session.rows(&place.columns()).await?;
    let mut key = Vec::new();
    let mut kept_columns = Vec::new();
    for (index, row) in columns.iter().enumerate() {
        let data_type = text(row, 1)?;
        let exact = session.dialect().exact(&data_type);
        let Some(exact) = exact else {
            let column = text(row, 0)?;
            return refuse(tr!(
                "Swale cannot keep values of the type %{data_type}, as in %{name}.%{column}.",
                data_type,
                name,
                column
            ));
        };
        if let Some(place) = row.get(2).cloned().flatten() {
            key.push((
                place.parse::<usize>().context(said!("The place of a key column is not a number"))?,
                index,
            ));
        }
        let (is_generated, sets_itself) = (is_true(row, 3), is_true(row, 4));
        kept_columns.push(KeptColumn { name: text(row, 0)?, data_type, exact, is_generated, sets_itself });
    }
    if kept_columns.is_empty() {
        return refuse(tr!("%{name} no longer exists.", name));
    }
    if key.is_empty() {
        return refuse(tr!("%{name} has no primary key, so nothing names its rows.", name));
    }
    key.sort_unstable();
    let key: Vec<usize> = key.into_iter().map(|(_, index)| index).collect();
    if let Some(index) = key.iter().find(|index| !kept_columns[**index].exact.names_a_row()) {
        let column = &kept_columns[*index];
        return refuse(tr!(
            "The key %{column} of %{name} has the type %{data_type}, which does not name a row exactly.",
            column = column.name,
            name,
            data_type = column.data_type
        ));
    }

    let about = session.rows(&place.about()).await?;
    let about = about.first().with_context(|| said!("%{name} no longer exists", name))?;
    if let Some(reason) = about.get(1).and_then(Option::as_deref).filter(|reason| !reason.is_empty()) {
        return refuse(format!("{name} {}", tr!(reason)));
    }
    let referenced_by = read_references(&session.rows(&place.references()).await?)?;
    let refers_to_itself = referenced_by.iter().any(|own| own.schema == schema && own.table == name);
    Ok(TableFacts {
        kept: KeptTable { schema: schema.into(), name: name.into(), columns: kept_columns, key },
        has_triggers: is_true(about, 0),
        referenced_by,
        refers_to_itself,
    })
}

fn refuse<T>(reason: String) -> Result<T> {
    Err(CannotBeKept::because(reason).into())
}

/// One row per column of each foreign key, the columns of one key next to each other.
fn read_references(rows: &[Row]) -> Result<Vec<Reference>> {
    let mut references: Vec<(String, Reference)> = Vec::new();
    for row in rows {
        let constraint = text(row, 0)?;
        let (column, parent_column) = (text(row, 3)?, text(row, 4)?);
        if let Some((last, reference)) = references.last_mut()
            && *last == constraint
        {
            reference.columns.push(column);
            reference.parent_columns.push(parent_column);
            continue;
        }
        let reference = Reference {
            schema: text(row, 1)?,
            table: text(row, 2)?,
            columns: vec![column],
            parent_columns: vec![parent_column],
            on_delete: action(&text(row, 5)?),
            on_update: action(&text(row, 6)?),
        };
        references.push((constraint, reference));
    }
    Ok(references.into_iter().map(|(_, reference)| reference).collect())
}

/// PostgreSQL writes one letter, the others write the words.
fn action(name: &str) -> Action {
    match name.to_ascii_uppercase().as_str() {
        "CASCADE" | "C" => Action::Cascade,
        "SET NULL" | "SET DEFAULT" | "N" | "D" => Action::SetOther,
        _ => Action::Refuse,
    }
}

/// A table by its quoted names, for the questions below. Every engine answers with the same columns.
struct Place {
    engine: Engine,
    schema: String,
    name: String,
}

impl Place {
    /// Name, type, place in the key or NULL, whether the server calculates it, whether it does so at each update.
    fn columns(&self) -> String {
        let Self { schema, name, .. } = self;
        match self.engine {
            Engine::MySql => format!(
                "SELECT c.COLUMN_NAME, c.COLUMN_TYPE, k.ORDINAL_POSITION,
                        c.EXTRA LIKE '%VIRTUAL%' OR c.EXTRA LIKE '%STORED%' OR c.EXTRA LIKE '%PERSISTENT%',
                        c.EXTRA LIKE '%on update%'
                 FROM information_schema.COLUMNS c
                 LEFT JOIN information_schema.KEY_COLUMN_USAGE k ON k.CONSTRAINT_NAME = 'PRIMARY'
                    AND k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME
                    AND k.COLUMN_NAME = c.COLUMN_NAME
                 WHERE c.TABLE_SCHEMA = {schema} AND c.TABLE_NAME = {name}
                 ORDER BY c.ORDINAL_POSITION"
            ),
            Engine::Sqlite => format!(
                "SELECT name, type, nullif(pk, 0), hidden IN (2, 3), 0
                 FROM pragma_table_xinfo({name}, {schema}) WHERE hidden <> 1 ORDER BY cid"
            ),
            _ => format!(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod),
                        (SELECT k.place FROM pg_index i
                         CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, place)
                         WHERE i.indrelid = a.attrelid AND i.indisprimary AND k.attnum = a.attnum
                           AND k.place <= i.indnkeyatts),
                        coalesce(to_jsonb(a)->>'attgenerated', '') <> '', false
                 FROM pg_attribute a WHERE a.attrelid = {} AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY a.attnum",
                self.oid()
            ),
        }
    }

    /// Whether it has triggers, then why it cannot be kept at all, or nothing.
    fn about(&self) -> String {
        let Self { schema, name, .. } = self;
        match self.engine {
            Engine::MySql => format!(
                "SELECT EXISTS (SELECT 1 FROM information_schema.TRIGGERS
                                WHERE EVENT_OBJECT_SCHEMA = {schema} AND EVENT_OBJECT_TABLE = {name}),
                        CASE WHEN t.TABLE_TYPE <> 'BASE TABLE' THEN 'is not a plain table.'
                             WHEN t.ENGINE <> 'InnoDB' THEN 'has a storage engine without transactions.'
                             ELSE '' END
                 FROM information_schema.TABLES t WHERE t.TABLE_SCHEMA = {schema} AND t.TABLE_NAME = {name}"
            ),
            Engine::Sqlite => format!(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema
                                WHERE type = 'trigger' AND lower(tbl_name) = lower({name})),
                        CASE WHEN type <> 'table' THEN 'is not a plain table.'
                             WHEN schema <> 'main' THEN 'is in an attached file.' ELSE '' END
                 FROM pragma_table_list WHERE schema = {schema} AND name = {name}"
            ),
            _ => format!(
                "SELECT EXISTS (SELECT 1 FROM pg_trigger WHERE tgrelid = c.oid AND NOT tgisinternal),
                        CASE WHEN version() !~ '^PostgreSQL' THEN 'is on a server that is not PostgreSQL itself.'
                             WHEN c.relkind NOT IN ('r', 'p') THEN 'is not a plain table.'
                             WHEN c.relispartition THEN 'is a part of another table.'
                             WHEN c.relkind = 'r' AND EXISTS (SELECT 1 FROM pg_inherits WHERE inhparent = c.oid)
                                THEN 'has tables that inherit from it.'
                             WHEN EXISTS (SELECT 1 FROM pg_rewrite WHERE ev_class = c.oid)
                                THEN 'has rules that change what a statement does.'
                             WHEN c.relrowsecurity THEN 'has row level security, which can hide rows from Swale.'
                             ELSE '' END
                 FROM pg_class c WHERE c.oid = {}",
                self.oid()
            ),
        }
    }

    /// Name of the key, schema and table that refer, their column, our column, on delete, on update.
    fn references(&self) -> String {
        let Self { schema, name, .. } = self;
        match self.engine {
            Engine::MySql => format!(
                "SELECT CONCAT(k.CONSTRAINT_SCHEMA, '.', k.TABLE_NAME, '.', k.CONSTRAINT_NAME),
                        k.TABLE_SCHEMA, k.TABLE_NAME, k.COLUMN_NAME, k.REFERENCED_COLUMN_NAME,
                        r.DELETE_RULE, r.UPDATE_RULE
                 FROM information_schema.KEY_COLUMN_USAGE k
                 JOIN information_schema.REFERENTIAL_CONSTRAINTS r
                   ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME
                  AND r.TABLE_NAME = k.TABLE_NAME
                 WHERE k.REFERENCED_TABLE_SCHEMA = {schema} AND k.REFERENCED_TABLE_NAME = {name}
                 ORDER BY 1, k.ORDINAL_POSITION"
            ),
            // A key without column names refers to the primary key.
            Engine::Sqlite => format!(
                "SELECT m.name || '.' || f.id, 'main', m.name, f.\"from\",
                        coalesce(f.\"to\", (SELECT name FROM pragma_table_info({name}, {schema})
                                            WHERE pk = f.seq + 1)),
                        f.on_delete, f.on_update
                 FROM sqlite_schema m, pragma_foreign_key_list(m.name) f
                 WHERE m.type = 'table' AND lower(f.\"table\") = lower({name}) ORDER BY m.name, f.id, f.seq"
            ),
            _ => format!(
                "SELECT k.oid, n.nspname, c.relname, own.attname, parent.attname, k.confdeltype, k.confupdtype
                 FROM pg_constraint k
                 JOIN pg_class c ON c.oid = k.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace
                 CROSS JOIN LATERAL unnest(k.conkey, k.confkey) WITH ORDINALITY AS u(own, parent, place)
                 JOIN pg_attribute own ON own.attrelid = k.conrelid AND own.attnum = u.own
                 JOIN pg_attribute parent ON parent.attrelid = k.confrelid AND parent.attnum = u.parent
                 WHERE k.contype = 'f' AND k.conparentid = 0 AND k.confrelid = {} ORDER BY k.oid, u.place",
                self.oid()
            ),
        }
    }

    fn oid(&self) -> String {
        format!(
            "(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = {} AND c.relname = {})",
            self.schema, self.name
        )
    }
}

/// A name as a string.
fn quote(engine: Engine, name: &str) -> String {
    let name = if engine == Engine::MySql { name.replace('\\', "\\\\") } else { name.to_owned() };
    format!("'{}'", name.replace('\'', "''"))
}

fn text(row: &Row, index: usize) -> Result<String> {
    row.get(index).cloned().flatten().context(said!("The server left out a value it always sends"))
}

fn is_true(row: &Row, index: usize) -> bool {
    row.get(index).and_then(Option::as_deref).is_some_and(|value| value == "t" || value == "1")
}
