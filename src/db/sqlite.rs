//! SQLite, which is a file and not a server. Its calls block, so they run on threads made for that.

mod bound;
mod changing;
mod rows;

pub use rows::statements;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use rusqlite::{
    Batch, Connection, Error, InterruptHandle, OpenFlags, Statement,
    fallible_iterator::FallibleIterator as _,
    hooks::{AuthAction, AuthContext, Authorization},
    types::ValueRef,
};

use super::{
    Column, Engine, KeyColumn, Page, Position, QueryResult, Relation, RelationKind, Row, Selection, Table,
    edit::{self, Changed},
    script,
    sql::quote_identifier,
};
use crate::connection_url;
use crate::settings::{page_rows, time_limit};

/// How long to wait while another program writes to the file.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How many steps SQLite takes between two looks at the clock, a few milliseconds.
const STEPS_PER_CHECK: i32 = 100_000;

/// The names under which a table offers its row number, unless a column took the name.
const ROW_NUMBER_NAMES: [&str; 3] = ["rowid", "_rowid_", "oid"];

pub struct Sqlite {
    path: PathBuf,
    /// Only reads. Each approved change gets a connection of its own.
    connection: Arc<Mutex<Connection>>,
    interrupt: InterruptHandle,
    /// Stops the change that is running.
    interrupt_change: Arc<Mutex<Option<InterruptHandle>>>,
}

impl Sqlite {
    pub async fn connect(url: &str, _password: Option<&str>) -> Result<Self> {
        let path =
            connection_url::parse(url).context(said!("This is not a valid connection URL"))?.url.database;
        let path = PathBuf::from(path);
        let opened = path.clone();
        let connection =
            tokio::task::spawn_blocking(move || open(&opened, OpenFlags::SQLITE_OPEN_READ_ONLY)).await??;
        Ok(Self {
            path,
            interrupt_change: Arc::default(),
            interrupt: connection.get_interrupt_handle(),
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    pub fn is_closed(&self) -> bool {
        false
    }

    /// A file holds one database.
    pub async fn current_database(&self) -> Result<String> {
        Ok(String::new())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Files that a statement attached count as schemas, next to `main`.
    pub async fn relations(&self) -> Result<Vec<Relation>> {
        // Shadow tables are the inside of a virtual table, such as a full text index.
        let rows = self
            .rows(
                "SELECT schema, name, type FROM pragma_table_list
                 WHERE type <> 'shadow' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY schema, name"
                    .to_owned(),
            )
            .await?;
        rows.iter().map(read_relation).collect()
    }

    /// The rows of each table of the file, or None for those that were not counted within the time. A connection of
    /// its own counts, so nothing else waits for it.
    pub async fn count_rows(&self, time: Duration) -> Result<Vec<(Relation, Option<u64>)>> {
        let mut tables = self.relations().await?;
        tables.retain(|relation| relation.schema == "main" && relation.kind == RelationKind::Table);
        let path = self.path.clone();
        let counting = tokio::task::spawn_blocking(move || {
            let mut connection = open(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let end = Instant::now() + time;
            connection
                .progress_handler(STEPS_PER_CHECK, Some(move || Instant::now() > end))
                .map_err(describe)?;
            let count = |relation: &Relation| {
                let statement = format!("SELECT count(*) FROM main.{}", quote_identifier(&relation.name));
                let count: i64 = connection.query_row(&statement, [], |row| row.get(0)).ok()?;
                u64::try_from(count).ok()
            };
            let counted = tables.into_iter().map(|table| {
                let rows = count(&table);
                (table, rows)
            });
            Ok(counted.collect())
        });
        counting.await?
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let rows = self
            .rows(format!(
                "SELECT name, type, pk FROM pragma_table_xinfo({}, {}) WHERE hidden <> 1",
                quote_literal(&relation.name),
                quote_literal(&relation.schema)
            ))
            .await?;
        if rows.is_empty() {
            bail!(said!(
                "%{schema}.%{relation} no longer exists or has no columns",
                schema = relation.schema,
                relation = relation.name
            ));
        }
        let columns = rows.iter().map(read_column).collect::<Result<_>>()?;
        let mut key = Vec::new();
        for row in &rows {
            let place: usize = text(row, 2)?.parse()?;
            if place > 0 {
                key.push((place, KeyColumn { name: text(row, 0)?, data_type: text(row, 1)? }));
            }
        }
        key.sort_by_key(|(place, _)| *place);
        Ok(Table { relation, columns, key: key.into_iter().map(|(_, column)| column).collect() })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let limit = page_rows();
        let place = self.place_columns(table).await?;
        let mut rows = self.rows(page_statement(table, &place, selection, position, limit)).await?;
        let next = match rows.last() {
            Some(last_row) if rows.len() == limit => {
                if place.is_empty() || selection.sort.is_some() {
                    let skipped = if let Position::Offset(skipped) = position { *skipped } else { 0 };
                    Some(Position::Offset(skipped + rows.len()))
                } else {
                    let first = table.columns.len();
                    let place =
                        (first..last_row.len()).map(|index| text(last_row, index)).collect::<Result<_>>()?;
                    Some(Position::AfterKey(place))
                }
            }
            _ => None,
        };
        for row in &mut rows {
            row.truncate(table.columns.len());
        }
        Ok(Page { rows, next })
    }

    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        let connection = self.connection.clone();
        let statement = statement.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut connection = connection.lock().unwrap_or_else(PoisonError::into_inner);
            run_in_time(&mut connection, &statement, max_rows)
        })
        .await?
    }

    /// Runs an approved text, which may write. Each statement is saved by itself, unless the text has a
    /// transaction of its own.
    /// shortcut: temporary tables end with the text that made them, upgrade when people miss them.
    pub(in crate::db) async fn run_and_change(
        &self,
        text: &str,
        expected_rows: Option<u64>,
        max_rows: usize,
    ) -> Result<Changed> {
        let (path, interrupt) = (self.path.clone(), self.interrupt_change.clone());
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut connection = open_to_change(&path)?;
            let remember = |handle| *interrupt.lock().unwrap_or_else(PoisonError::into_inner) = handle;
            remember(Some(connection.get_interrupt_handle()));
            if expected_rows.is_some() {
                connection.execute_batch("BEGIN IMMEDIATE").map_err(describe)?;
            }
            let result = run_in_time(&mut connection, &text, max_rows);
            remember(None);
            let result = result?;
            if let Some(expected) = expected_rows {
                // Without the rows that triggers and foreign keys changed, which the person did not see counted.
                let hit = connection.changes();
                if hit != expected {
                    connection.execute_batch("ROLLBACK").map_err(describe)?;
                    bail!(edit::other_row_count(expected, Some(hit), true));
                }
                connection.execute_batch("COMMIT").map_err(describe)?;
                return Ok(Changed { result, affected_rows: Some(hit) });
            }
            if !connection.is_autocommit() {
                bail!(said!("Nothing was saved, because the text starts a transaction and does not end it"));
            }
            let has_rows = !result.columns.is_empty();
            let statements = script::statements(&text, Engine::Sqlite);
            let counts_rows =
                statements.iter().any(|statement| script::counts_changed_rows(statement, has_rows));
            Ok(Changed { result, affected_rows: counts_rows.then(|| connection.total_changes()) })
        })
        .await?
    }

    pub async fn cancel(&self) -> Result<()> {
        self.interrupt.interrupt();
        if let Some(change) = &*self.interrupt_change.lock().unwrap_or_else(PoisonError::into_inner) {
            change.interrupt();
        }
        Ok(())
    }

    /// The columns that say where a row is stored. Empty for views and virtual tables.
    async fn place_columns(&self, table: &Table) -> Result<Vec<String>> {
        let rows = self
            .rows(format!(
                "SELECT type, wr FROM pragma_table_list WHERE schema = {} AND name = {}",
                quote_literal(&table.relation.schema),
                quote_literal(&table.relation.name)
            ))
            .await?;
        let row = rows
            .first()
            .with_context(|| said!("%{relation} no longer exists", relation = table.relation.name))?;
        let (kind, is_stored_by_key) = (text(row, 0)?, text(row, 1)? == "1");
        if kind != "table" {
            return Ok(Vec::new());
        }
        if is_stored_by_key {
            return Ok(table.key.iter().map(|column| column_name(&column.name)).collect());
        }
        // Not the primary key, which may hold NULL more than once here.
        let is_free =
            |name: &&str| !table.columns.iter().any(|column| column.name.eq_ignore_ascii_case(name));
        Ok(ROW_NUMBER_NAMES.into_iter().find(is_free).map(column_name).into_iter().collect())
    }

    async fn rows(&self, statement: String) -> Result<Vec<Row>> {
        Ok(self.run(&statement, usize::MAX).await?.rows)
    }
}

/// Never makes a file that is not there.
fn open(path: &Path, access: OpenFlags) -> Result<Connection> {
    // SQLite says the same for a missing file and for one it may not read.
    if !path.exists() {
        bail!(said!("%{path} does not exist", path = path.display()));
    }
    let connection =
        Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(describe)?;
    connection.busy_timeout(BUSY_TIMEOUT).map_err(describe)?;
    // Nothing is read before the first statement, so another kind of file only shows now.
    connection.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())).map_err(describe)?;
    Ok(connection)
}

fn open_to_change(path: &Path) -> Result<Connection> {
    let mut connection = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    connection.authorizer(Some(stay_in_this_file)).map_err(describe)?;
    Ok(connection)
}

/// SQLite asks this about everything a text wants to do. Whoever approved a change saw one file, so no other file
/// is reached. Loading extensions is off in SQLite itself, and refused here in case that changes.
fn stay_in_this_file(context: AuthContext) -> Authorization {
    let is_allowed = match context.action {
        // A plain VACUUM attaches a file without a name for itself.
        AuthAction::Attach { filename } => filename.is_empty(),
        AuthAction::Function { function_name } => !function_name.eq_ignore_ascii_case("load_extension"),
        AuthAction::Pragma { pragma_name, .. } => !pragma_name.to_ascii_lowercase().ends_with("_directory"),
        AuthAction::Unknown { .. } => false,
        _ => true,
    };
    if is_allowed { Authorization::Allow } else { Authorization::Deny }
}

fn run_in_time(connection: &mut Connection, text: &str, max_rows: usize) -> Result<QueryResult> {
    let started = Instant::now();
    let is_late = move || started.elapsed() > time_limit();
    connection.progress_handler(STEPS_PER_CHECK, Some(is_late)).map_err(describe)?;
    read_statements(connection, text, max_rows)
        .map_err(|error| if is_late() { took_too_long() } else { describe(error) })
}

fn took_too_long() -> anyhow::Error {
    anyhow!(said!("The statement took longer than %{seconds} seconds", seconds = time_limit().as_secs()))
}

fn read_statements(connection: &Connection, text: &str, max_rows: usize) -> rusqlite::Result<QueryResult> {
    let mut result = QueryResult::default();
    let mut statements = Batch::new(connection, text);
    while let Some(mut statement) = statements.next()? {
        let answer = read_statement(&mut statement, max_rows)?;
        // A later statement replaces what an earlier one returned.
        if !answer.columns.is_empty() {
            result = answer;
        }
    }
    Ok(result)
}

fn read_statement(statement: &mut Statement, max_rows: usize) -> rusqlite::Result<QueryResult> {
    let mut result = QueryResult::default();
    let mut rows = statement.raw_query();
    while let Some(row) = rows.next()? {
        // Not before the first row: only running it shows SQLite that another program changed the table.
        if result.columns.is_empty() {
            result.columns = read_columns(row.as_ref());
        }
        if result.rows.len() == max_rows {
            result.is_cut = true;
            break;
        }
        let cells = (0..result.columns.len()).map(|index| row.get_ref(index).map(read_cell));
        result.rows.push(cells.collect::<rusqlite::Result<_>>()?);
    }
    drop(rows);
    if result.columns.is_empty() {
        result.columns = read_columns(statement);
    }
    Ok(result)
}

fn read_columns(statement: &Statement) -> Vec<Column> {
    let columns = statement.columns().into_iter().map(|column| {
        let data_type = column.decl_type().unwrap_or_default().to_owned();
        Column { name: column.name().to_owned(), is_numeric: is_numeric(&data_type), data_type }
    });
    columns.collect()
}

fn read_cell(value: ValueRef) -> Option<String> {
    match value {
        ValueRef::Null => None,
        ValueRef::Integer(number) => Some(number.to_string()),
        // Keeps the ".0" that tells a real number from an integer.
        ValueRef::Real(number) => Some(format!("{number:?}")),
        ValueRef::Text(text) => Some(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(bytes) => {
            let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            Some(format!("0x{digits}"))
        }
    }
}

/// Leaves out the statement, which the client repeats in some errors.
fn describe(error: Error) -> anyhow::Error {
    match error {
        Error::SqliteFailure(_, Some(message)) => anyhow!("{message}"),
        Error::SqlInputError { msg, .. } => anyhow!("{msg}"),
        other => anyhow!("{other}"),
    }
}

/// Selects every column cut to the cell limit, then where each row is stored, which the next page
/// starts from. Written as literals, because a key in SQLite may mix numbers, text and bytes.
fn page_statement(
    table: &Table,
    place: &[String],
    selection: &Selection,
    position: &Position,
    limit: usize,
) -> String {
    let max_chars = selection.value_length.max_chars();
    let cells = table.columns.iter().map(|column| cell(column, max_chars));
    let place_literals = place.iter().map(|name| format!("quote({name})"));
    let selected = cells.chain(place_literals).collect::<Vec<_>>().join(", ");
    let schema = quote_identifier(&table.relation.schema);
    let name = quote_identifier(&table.relation.name);

    let mut statement = format!("SELECT {selected} FROM {schema}.{name} AS t");
    let mut conditions = Vec::new();
    if !selection.filter.trim().is_empty() {
        // The line break ends a comment in the filter before it reaches the parenthesis.
        conditions.push(format!("({}\n)", selection.filter));
    }
    if let Position::AfterKey(last) = position {
        conditions.push(format!("({}) > ({})", place.join(", "), last.join(", ")));
    }
    if !conditions.is_empty() {
        statement += &format!(" WHERE {}", conditions.join(" AND "));
    }
    let mut order = Vec::new();
    if let Some(sort) = &selection.sort {
        let direction = if sort.descending { "DESC" } else { "ASC" };
        order.push(format!("{} {direction} NULLS LAST", column_name(&sort.column)));
        if place.is_empty() {
            // Keeps rows with the same value in the same order on every page.
            order.extend((1..=table.columns.len()).map(|number| number.to_string()));
        }
    }
    order.extend_from_slice(place);
    if !order.is_empty() {
        statement += &format!(" ORDER BY {}", order.join(", "));
    }
    statement += &format!(" LIMIT {limit}");
    if let Position::Offset(skipped) = position {
        statement += &format!(" OFFSET {skipped}");
    }
    statement
}

fn cell(column: &Column, max_chars: Option<usize>) -> String {
    let length = max_chars.map(|limit| format!(", {limit}")).unwrap_or_default();
    format!("substr({}, 1{length})", column_name(&column.name))
}

fn column_name(name: &str) -> String {
    format!("t.{}", quote_identifier(name))
}

/// SQLite has no backslash escapes.
fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Reads a declared type roughly like SQLite does, which accepts any word there.
fn is_numeric(data_type: &str) -> bool {
    let data_type = data_type.to_ascii_uppercase();
    ["INT", "REAL", "FLOA", "DOUB", "NUMERIC", "DECIMAL"].iter().any(|word| data_type.contains(word))
}

fn read_relation(row: &Row) -> Result<Relation> {
    let (schema, name) = (text(row, 0)?, text(row, 1)?);
    let kind = if text(row, 2)? == "view" { RelationKind::View } else { RelationKind::Table };
    let id = format!("{}.{}", quote_identifier(&schema), quote_identifier(&name));
    Ok(Relation { id, schema, name, kind, estimated_rows: None })
}

fn read_column(row: &Row) -> Result<Column> {
    let data_type = text(row, 1)?;
    Ok(Column { name: text(row, 0)?, is_numeric: is_numeric(&data_type), data_type })
}

fn text(row: &Row, index: usize) -> Result<String> {
    row.get(index).cloned().flatten().context(said!("SQLite left out a value it always gives"))
}
