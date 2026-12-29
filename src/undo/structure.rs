//! Keeps a column that is dropped, and brings it back with its values, default, indexes and constraints.

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    CannotBeKept, Loss, Outlook, Proof,
    back::{CHANGED_MEANWHILE, OtherShape, Preview, Previewing},
    dropped::{self, DroppedObject, Object, Renamed},
    effects,
    facts::{self, TableFacts},
    file_table::{self, FileTable},
    keeping::{KEYS_AT_ONCE, Keeping, Lock, Pages, amount, rows_by_key, set_exact},
    record::{Header, KeptColumn, KeptTable},
    statement::{DroppedColumn, find_table},
    store::{Reader, Store, size},
};
use crate::{
    db::{
        Engine, Row,
        edit::{Dialect, SqlSession},
    },
    guard::{Token, read_tokens},
};

/// What a record holds beside rows: how the structure of its table goes back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Structure {
    /// The lines behind the header are `OldValue`.
    ColumnDropped(ColumnDefinition),
    /// A column came back. Its values are in the record of the change that dropped it, and dropping it again
    /// keeps them anew.
    ColumnAdded(String),
    /// A table or a database. The output of the engine's own tool follows.
    Dropped(DroppedObject),
    /// It came back, and dropping it again keeps it anew.
    Added(Object),
    /// The lines behind the header are its rows.
    FileTableDropped(FileTable),
    FileTableAdded(Object),
}

impl Structure {
    /// Whether the programs of the engine are needed.
    pub fn needs_tools(&self) -> bool {
        matches!(self, Self::Dropped(_) | Self::Added(_))
    }

    pub(super) fn renamed(&self) -> Option<Renamed> {
        match self {
            Self::Dropped(dropped) => dropped.renamed(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDefinition {
    pub column: KeptColumn,
    /// Makes the column, before the values.
    add: String,
    /// Its default, whether it may be empty, its indexes and constraints, after the values.
    complete: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct OldValue {
    key: Vec<String>,
    value: Option<String>,
}

/// One table without its column, and everything that is needed to bring the column back.
struct Plan {
    after: KeptTable,
    /// Only the key and the column.
    values: KeptTable,
    definition: ColumnDefinition,
}

impl Plan {
    async fn read(session: &mut impl SqlSession, dropped: &DroppedColumn) -> Result<Self> {
        let engine = session.dialect().engine();
        if engine == Engine::MySql {
            // It would commit in the middle of coming back, so a failure could leave half of it.
            bail!(CannotBeKept::because(tr!("Swale cannot bring back a column in MySQL yet.")));
        }
        let (schema, name) = find_table(session, &dropped.written_table).await?;
        let table = facts::read(session, &schema, &name).await?;
        let TableFacts { kept, has_triggers, .. } = table;
        if has_triggers {
            let reason = tr!("%{name} has triggers, which would run while the values come back.", name);
            bail!(CannotBeKept::because(reason));
        }
        let is_dropped = |column: &KeptColumn| match engine {
            // Outside of quotes, PostgreSQL makes the letters small.
            Engine::Postgres => column.name == dropped.column,
            _ => column.name.eq_ignore_ascii_case(&dropped.column),
        };
        let place = kept.columns.iter().position(is_dropped);
        let place = place.with_context(|| CannotBeKept::because(tr!("%{name} has no such column.", name)))?;
        let column = kept.columns[place].clone();
        if kept.key.contains(&place) || column.is_generated {
            let reason =
                tr!("%{column} is part of the key or calculated by the server.", column = column.name);
            bail!(CannotBeKept::because(reason));
        }
        let (add, complete) = match engine {
            Engine::Postgres => postgres_definition(session, &kept, &column).await?,
            _ => sqlite_definition(session, &kept, &column).await?,
        };
        let key_columns = kept.key.iter().map(|index| kept.columns[*index].clone());
        let values = KeptTable {
            columns: key_columns.chain([column.clone()]).collect(),
            key: (0..kept.key.len()).collect(),
            ..kept.clone()
        };
        let mut after = kept;
        after.columns.remove(place);
        for index in &mut after.key {
            *index -= usize::from(*index > place);
        }
        Ok(Self { after, values, definition: ColumnDefinition { column, add, complete } })
    }
}

/// What the review can promise. Only reads.
pub async fn outlook(
    session: &mut impl SqlSession,
    store: &Store,
    dropped: &DroppedColumn,
) -> Result<Outlook> {
    let plan = Plan::read(session, dropped).await?;
    let amount = amount(session, &plan.values, "1 = 1").await?;
    let room = store.room()?;
    if amount.bytes / 4 > room {
        let reason = tr!(
            "The column is %{bytes}, and there is room for %{room}.",
            bytes = size(amount.bytes),
            room = size(room)
        );
        let column = &plan.definition.column.name;
        let lost = vec![tr!(
            "%{rows} values in %{after}.%{column}",
            rows = amount.rows,
            after = plan.after.name,
            column
        )];
        return Ok(Outlook::CannotBeUndone(Loss { reason, lost, needs_room: true }));
    }
    Ok(Outlook::kept(vec![tr!("The column comes back behind the others.")]))
}

/// Keeps the column and drops it. The caller has begun the transaction and ends it.
pub(super) async fn drop_column<'a>(
    session: &mut impl SqlSession,
    statement: &str,
    dropped: &DroppedColumn,
    keeping: &Keeping<'a>,
    undoes: &[String],
) -> Result<Proof<'a>> {
    if session.dialect().engine() == Engine::Postgres {
        // Nobody may write a value between the copy and the end of the column.
        session.execute(&format!("LOCK TABLE {} IN ACCESS EXCLUSIVE MODE", dropped.written_table)).await?;
    }
    let plan = Plan::read(session, dropped).await?;
    let structure = Structure::ColumnDropped(plan.definition.clone());
    let mut record = keeping.structure_record(plan.after.clone(), structure)?;
    set_exact(session, true).await?;
    let mut pages = Pages::start(session, &plan.values, "1 = 1").await?;
    while let Some(rows) = pages.next(session).await? {
        for mut cells in rows {
            let key = plan.values.key_of(&cells).context(said!("A key without a value"))?;
            let value = cells.pop().flatten();
            if let Some(record) = &mut record {
                record.line(&OldValue { key, value })?;
            }
        }
    }
    set_exact(session, false).await?;
    session.execute(statement).await?;
    let now = facts::read(session, &plan.after.schema, &plan.after.name).await?;
    ensure!(now.kept == plan.after, CannotBeKept::because(tr!("The server changed more than this column.")));
    keeping.finish_record(record, undoes)
}

/// Why the structure cannot go back now, or None.
pub(super) async fn is_as_left(session: &mut impl SqlSession, header: &Header) -> Result<Option<String>> {
    let checked = match &header.structure {
        Some(Structure::Dropped(dropped)) => dropped::check_name(session, &dropped.object).await,
        Some(Structure::Added(object)) => dropped::check_present(session, object).await,
        Some(Structure::FileTableDropped(_)) => file_table::check_name(session, &header.tables[0].name).await,
        Some(Structure::FileTableAdded(Object::Table { name, .. })) => {
            match file_table::exists(session, name).await? {
                true => Ok(()),
                false => Err(OtherShape(tr!("%{name} is gone.", name)).into()),
            }
        }
        _ => super::back::same_tables(session, &header.tables).await.map(drop),
    };
    match checked {
        Ok(()) => Ok(None),
        Err(error) => match error.downcast::<OtherShape>() {
            Ok(OtherShape(reason)) => Ok(Some(reason)),
            Err(error) => Err(error),
        },
    }
}

/// The statements that bring a column back, in batches out of its record.
struct Return<'a> {
    table: &'a KeptTable,
    definition: &'a ColumnDefinition,
    values: KeptTable,
    reader: Reader,
}

impl<'a> Return<'a> {
    fn of(store: &Store, id: &str, table: &'a KeptTable, definition: &'a ColumnDefinition) -> Result<Self> {
        let mut reader = store.read(id)?;
        reader.line::<Header>()?.context(said!("The record of this change is empty"))?;
        let key_columns = table.key.iter().map(|index| table.columns[*index].clone());
        let values = KeptTable {
            columns: key_columns.chain([definition.column.clone()]).collect(),
            key: (0..table.key.len()).collect(),
            ..table.clone()
        };
        Ok(Self { table, definition, values, reader })
    }

    fn next(&mut self) -> Result<Vec<OldValue>> {
        let mut batch = Vec::new();
        let mut bytes = 0;
        while batch.len() < KEYS_AT_ONCE && bytes < super::back::STATEMENT_BYTES {
            let Some(old) = self.reader.line::<OldValue>()? else { break };
            bytes += old.value.as_ref().map_or(0, String::len);
            batch.push(old);
        }
        Ok(batch)
    }

    /// None when all values of the batch are NULL, as the new column is.
    fn statement(&self, dialect: &impl Dialect, batch: &[OldValue]) -> Result<Option<String>> {
        let column = &self.definition.column;
        let name = dialect.identifier(&column.name);
        let mut cases = String::new();
        let mut conditions = Vec::new();
        for old in batch {
            let Some(value) = &old.value else { continue };
            let condition = effects::own_key_condition(dialect, &self.values, &old.key)?;
            cases += &format!(
                " WHEN {condition} THEN {}",
                dialect.exact_key(&column.data_type, column.exact, value)?
            );
            conditions.push(condition);
        }
        let table = effects::table_name(dialect, self.table);
        // shortcut: the review asks for the name of the table, because the guard does not follow an OR. Send one
        // statement for each row when that is in the way.
        Ok((!conditions.is_empty()).then(|| {
            format!("UPDATE {table} SET {name} = CASE{cases} END WHERE {}", conditions.join(" OR "))
        }))
    }
}

pub(super) fn preview(
    dialect: &impl Dialect,
    store: &Store,
    id: &str,
    tables: &[KeptTable],
    structure: &Structure,
    new_name: Option<&str>,
) -> Result<Preview> {
    if structure.needs_tools() {
        return Ok(dropped::preview(dialect, structure, new_name));
    }
    if let Structure::FileTableAdded(object) = structure {
        let mut preview = Previewing::default();
        preview.add(object.drop_statement(dialect));
        return Ok(preview.finish());
    }
    let table = tables.first().context(said!("The record of this change names no table"))?;
    if let Structure::FileTableDropped(file_table) = structure {
        return file_table::preview(dialect, store, id, table, file_table);
    }
    let mut preview = Previewing::default();
    match structure {
        Structure::ColumnAdded(column) => preview.add(drop_statement(dialect, table, column)),
        Structure::ColumnDropped(definition) => {
            let mut back = Return::of(store, id, table, definition)?;
            preview.add(definition.add.clone());
            loop {
                let batch = back.next()?;
                if batch.is_empty() {
                    break;
                }
                if let Some(statement) = back.statement(dialect, &batch)? {
                    preview.add(statement);
                }
            }
            for statement in &definition.complete {
                preview.add(statement.clone());
            }
        }
        _ => bail!(said!("This change is not about a column")),
    }
    Ok(preview.finish())
}

fn drop_statement(dialect: &impl Dialect, table: &KeptTable, column: &str) -> String {
    format!("ALTER TABLE {} DROP COLUMN {}", effects::table_name(dialect, table), dialect.identifier(column))
}

/// Brings the column back, or drops it again. The caller has begun the transaction and ends it.
pub(super) async fn go<'a>(
    session: &mut impl SqlSession,
    store: &Store,
    id: &str,
    tables: &[KeptTable],
    structure: &Structure,
    approved: &Preview,
    keeping: &Keeping<'a>,
) -> Result<Proof<'a>> {
    let undoes = [id.to_owned()];
    if let Structure::FileTableAdded(object) = structure {
        let statement = object.drop_statement(session.dialect());
        ensure!(approved.shown == [statement.clone()], said!(CHANGED_MEANWHILE));
        let written = object.quoted(session.dialect());
        return file_table::drop_table(session, &statement, &written, keeping, &undoes).await;
    }
    let table = tables.first().context(said!("The record of this change names no table"))?;
    let definition = match structure {
        Structure::FileTableDropped(file_table) => {
            return file_table::go(session, store, id, table, file_table, approved, keeping).await;
        }
        Structure::ColumnDropped(definition) => definition,
        Structure::ColumnAdded(column) => {
            let statement = drop_statement(session.dialect(), table, column);
            ensure!(approved.shown == [statement.clone()], said!(CHANGED_MEANWHILE));
            let written_table = effects::table_name(session.dialect(), table);
            let dropped = DroppedColumn { written_table, column: column.clone() };
            return drop_column(session, &statement, &dropped, keeping, &undoes).await;
        }
        _ => bail!(said!("This change is not about a column")),
    };
    if session.dialect().engine() == Engine::Postgres {
        let name = effects::table_name(session.dialect(), table);
        session.execute(&format!("LOCK TABLE {name} IN ACCESS EXCLUSIVE MODE")).await?;
    }
    super::back::same_tables(session, std::slice::from_ref(table)).await?;
    set_exact(session, true).await?;
    let mut sent = Previewing::default();
    let mut back = Return::of(store, id, table, definition)?;
    session.execute(&definition.add).await?;
    sent.add(definition.add.clone());
    loop {
        let batch = back.next()?;
        if batch.is_empty() {
            break;
        }
        let Some(statement) = back.statement(session.dialect(), &batch)? else { continue };
        session.execute(&statement).await?;
        sent.add(statement);
        // Rows that were deleted since stay away. The others have their value again.
        let keys: Vec<Vec<String>> = batch.iter().map(|old| old.key.clone()).collect();
        let now = rows_by_key(session, &back.values, &keys, Lock::No).await?;
        let is_back =
            |old: &OldValue| now.get(&old.key).is_none_or(|cells: &Row| cells.last() == Some(&old.value));
        ensure!(
            batch.iter().all(is_back),
            said!("A value did not come back as it was, so nothing was undone")
        );
    }
    set_exact(session, false).await?;
    for statement in &definition.complete {
        session.execute(statement).await.context(
            said!("The column cannot get its rules back, perhaps because of rows that are new since. Nothing was undone"),
        )?;
        sent.add(statement.clone());
    }
    ensure!(sent.finish().digest == approved.digest, said!(CHANGED_MEANWHILE));
    let now = facts::read(session, &table.schema, &table.name).await?.kept;
    let added = Structure::ColumnAdded(definition.column.name.clone());
    let record = keeping.structure_record(now, added)?;
    keeping.finish_record(record, &undoes)
}

/// Refuses whatever depends on the column and cannot be written down as one statement.
async fn postgres_definition(
    session: &mut impl SqlSession,
    table: &KeptTable,
    column: &KeptColumn,
) -> Result<(String, Vec<String>)> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let name = effects::table_name(session.dialect(), table);
    let own_name = session.dialect().identifier(&column.name);
    let place = format!(
        "a.attrelid = to_regclass({}) AND a.attname = {} AND NOT a.attisdropped",
        quote(&name),
        quote(&column.name)
    );
    // PostgreSQL 17.12 writes a `pg_attver` of its own into the options of every new column.
    let about = session
        .rows(&format!(
            "SELECT format_type(a.atttypid, a.atttypmod),
                    CASE WHEN a.attcollation NOT IN (0, t.typcollation) THEN (
                        SELECT quote_ident(n.nspname) || '.' || quote_ident(c.collname) FROM pg_collation c
                        JOIN pg_namespace n ON n.oid = c.collnamespace WHERE c.oid = a.attcollation) END,
                    pg_get_expr(d.adbin, d.adrelid), a.attnotnull, col_description(a.attrelid, a.attnum),
                    a.attidentity <> '' OR a.attacl IS NOT NULL
                        OR EXISTS (SELECT FROM unnest(a.attoptions) AS setting WHERE setting NOT LIKE 'pg_attver=%')
                        OR a.attstorage <> t.typstorage OR coalesce(to_jsonb(a)->>'attcompression', '') <> ''
                        OR coalesce((to_jsonb(a)->>'attstattarget')::int, -1) <> -1
             FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum WHERE {place}"
        ))
        .await?;
    let about = about.first().context(said!("The server does not describe this column"))?;
    let cell = |index: usize| about.get(index).and_then(Option::as_deref);
    let is_true = |index: usize| cell(index) == Some("t");
    if is_true(5) {
        let reason =
            tr!("%{column} has its own rights or storage settings, or numbers itself.", column = column.name);
        bail!(CannotBeKept::because(reason));
    }
    let data_type = cell(0).context(said!("The server does not name the type of this column"))?;
    let collation = cell(1).map(|collation| format!(" COLLATE {collation}")).unwrap_or_default();
    let add = format!("ALTER TABLE {name} ADD COLUMN {own_name} {data_type}{collation}");

    let mut complete = Vec::new();
    if let Some(default) = cell(2) {
        complete.push(format!("ALTER TABLE {name} ALTER COLUMN {own_name} SET DEFAULT {default}"));
    }
    if is_true(3) {
        complete.push(format!("ALTER TABLE {name} ALTER COLUMN {own_name} SET NOT NULL"));
    }
    if let Some(comment) = cell(4) {
        // Backslashes stay as they are, whatever the server is set to.
        let comment = comment.replace('\\', "\\\\").replace('\'', "''");
        complete.push(format!("COMMENT ON COLUMN {name}.{own_name} IS E'{comment}'"));
    }
    // An index of a constraint comes with the constraint. A NOT NULL is one of those since PostgreSQL 18.
    let depending = session
        .rows(&format!(
            "SELECT DISTINCT d.classid::regclass::text, d.objid::int8,
                    CASE WHEN k.contype = 'n' THEN ''
                         WHEN k.contype = 'f' AND k.conrelid <> a.attrelid THEN NULL
                         WHEN k.oid IS NOT NULL AND k.convalidated AND obj_description(k.oid, 'pg_constraint') IS NULL
                         THEN 'ALTER TABLE ' || {table_text} || ' ADD CONSTRAINT ' || quote_ident(k.conname) || ' '
                              || pg_get_constraintdef(k.oid)
                         WHEN i.indexrelid IS NOT NULL AND i.indisvalid AND NOT i.indisclustered
                              AND NOT i.indisreplident AND obj_description(i.indexrelid, 'pg_class') IS NULL
                              AND x.reltablespace = 0
                         THEN pg_get_indexdef(i.indexrelid)
                         WHEN d.classid = 'pg_attrdef'::regclass AND f.adnum = a.attnum THEN '' END
             FROM pg_attribute a
             JOIN pg_depend d ON d.refclassid = 'pg_class'::regclass AND d.refobjid = a.attrelid
                 AND d.refobjsubid = a.attnum
             LEFT JOIN pg_constraint k ON d.classid = 'pg_constraint'::regclass AND k.oid = d.objid
             LEFT JOIN pg_index i ON d.classid = 'pg_class'::regclass AND i.indexrelid = d.objid
             LEFT JOIN pg_class x ON x.oid = i.indexrelid
             LEFT JOIN pg_attrdef f ON d.classid = 'pg_attrdef'::regclass AND f.oid = d.objid
             WHERE {place} ORDER BY 1, 2",
            table_text = quote(&name)
        ))
        .await?;
    for row in depending {
        match row.get(2).and_then(Option::as_deref) {
            Some("") => {}
            Some(statement) => complete.push(statement.to_owned()),
            None => {
                let reason = tr!(
                    "Something else in the database depends on %{column}, or belongs to it.",
                    column = column.name
                );
                bail!(CannotBeKept::because(reason));
            }
        }
    }
    Ok((add, complete))
}

/// SQLite can only add simple columns, so only those can come back.
async fn sqlite_definition(
    session: &mut impl SqlSession,
    table: &KeptTable,
    column: &KeptColumn,
) -> Result<(String, Vec<String>)> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "''"));
    let about = session
        .rows(&format!(
            "SELECT c.\"notnull\", c.dflt_value, s.sql FROM pragma_table_xinfo({}) c
             JOIN sqlite_schema s ON s.type = 'table' AND s.name = {} WHERE c.name = {}",
            quote(&table.name),
            quote(&table.name),
            quote(&column.name)
        ))
        .await?;
    let about = about.first().context(said!("The file does not describe this column"))?;
    let cell = |index: usize| about.get(index).and_then(Option::as_deref);
    let refuse = |reason: &str| -> anyhow::Error { CannotBeKept::because(reason).into() };
    let source = cell(2).context(said!("The file does not say how the table was made"))?;
    let tokens = read_tokens(Engine::Sqlite, source)
        .ok_or_else(|| refuse(&tr!("Swale cannot read how this table was made.")))?;
    // Whose they are would need the whole grammar.
    if tokens.iter().any(|(token, _)| token.is_word("CHECK") || token.is_word("COLLATE")) {
        return Err(refuse(&tr!(
            "The table has checks or a sort order of its own, which might belong to this column."
        )));
    }
    let default = cell(1);
    let is_literal = |text: &str| {
        let tokens = read_tokens(Engine::Sqlite, text).unwrap_or_default();
        !tokens.iter().any(|(token, _)| match token {
            Token::Word(word) => !matches!(word.as_str(), "NULL" | "TRUE" | "FALSE"),
            Token::Symbol(symbol) => !matches!(symbol, '-' | '+' | '.'),
            _ => false,
        })
    };
    if default.is_some_and(|text| !is_literal(text)) {
        return Err(refuse(&tr!("SQLite cannot add a column again whose default is calculated.")));
    }
    let must_have_value = cell(0) == Some("1");
    if must_have_value && default.is_none_or(|text| text.eq_ignore_ascii_case("null")) {
        return Err(refuse(&tr!(
            "SQLite cannot add a column again that has to have a value but no default."
        )));
    }
    if default.is_some() && !must_have_value {
        // The default would take the place of every NULL.
        let empty = format!(
            "SELECT 1 FROM {} WHERE {} IS NULL LIMIT 1",
            effects::table_name(session.dialect(), table),
            session.dialect().identifier(&column.name)
        );
        if !session.rows(&empty).await?.is_empty() {
            return Err(refuse(&tr!(
                "SQLite would write the default into the rows that have no value here."
            )));
        }
    }
    let mut add = format!(
        "ALTER TABLE {} ADD COLUMN {} {}",
        effects::table_name(session.dialect(), table),
        session.dialect().identifier(&column.name),
        column.data_type
    );
    if must_have_value {
        add += " NOT NULL";
    }
    if let Some(default) = default {
        add += &format!(" DEFAULT {default}");
    }
    Ok((add, Vec::new()))
}
