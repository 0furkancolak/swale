//! MySQL and MariaDB over the text protocol, which returns every type as text.

mod bound;

use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use mysql_async::{
    ClientIdentity, Conn, DriverError, Error, Opts, OptsBuilder, QueryResult as Answer, SslOpts,
    TextProtocol, Value,
    consts::{ColumnType, StatusFlags},
    prelude::Queryable as _,
};
use tokio::sync::Mutex;
use url::Url;

use crate::undo::{self, Keeping, Proof};

use super::{
    Column, Engine, KeyColumn, Opening, Page, Position, QueryResult, Relation, RelationKind, Row, Selection,
    Table,
    edit::{self, Access, Applied, Change, Changed, ColumnRules, Dialect, EditRules, Exact, SqlSession},
    script,
};
use crate::{
    secrets::IsTunnelled,
    session_settings,
    settings::{page_rows, time_limit_seconds},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const SYSTEM_SCHEMAS: &str = "'information_schema', 'mysql', 'performance_schema', 'sys'";

/// The connection that reads refuses writes. Changes get one of their own.
const READ_ONLY: &str = "SET SESSION TRANSACTION READ ONLY";
/// The quoting below relies on backslash escapes.
const BACKSLASH_ESCAPES: &str =
    "SET SESSION sql_mode = REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', '')";
/// A strict server refuses a value that does not fit instead of storing something close to it. A row that someone
/// else is changing must not hold up saving forever.
const SAVING_SETUP: [&str; 3] = [
    BACKSLASH_ESCAPES,
    "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',STRICT_ALL_TABLES')",
    "SET SESSION innodb_lock_wait_timeout = 10",
];

/// No statement is changing data.
const NO_CONNECTION: u32 = 0;

const NUMERIC_TYPES: [&str; 9] =
    ["tinyint", "smallint", "mediumint", "int", "bigint", "decimal", "float", "double", "bit"];

/// Types whose text names exactly one value and compares in the order the server sorts them. The others do not:
/// a float is rounded, an enum sorts by its position, and a timestamp repeats when the clocks go back.
const RESUMABLE_KEY_TYPES: [&str; 22] = [
    "tinyint",
    "smallint",
    "mediumint",
    "int",
    "bigint",
    "decimal",
    "char",
    "varchar",
    "tinytext",
    "text",
    "mediumtext",
    "longtext",
    "binary",
    "varbinary",
    "tinyblob",
    "blob",
    "mediumblob",
    "longblob",
    "date",
    "datetime",
    "time",
    "uuid",
];

pub struct MySql {
    connection: Mutex<Conn>,
    /// For the second connection that stops what the first one runs.
    connection_id: u32,
    /// The connection on which a typed statement changes data.
    changing_id: AtomicU32,
    options: Opts,
    is_closed: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TlsMode {
    Off,
    /// Encrypts when the server can. It may continue without TLS at all, so refusing a certificate would not
    /// protect anything.
    Preferred,
    Verified,
}

impl MySql {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        Self::connect_with(url, &Opening { password, is_tunnelled: IsTunnelled::No, settings: &[] }).await
    }

    pub async fn connect_with(url: &str, opening: &Opening<'_>) -> Result<Self> {
        let (options, tls) = connection_options(url, opening.password)?;
        // They run in every session made with these options, also in the ones that change data.
        let setup = session_settings::as_mysql_statements(opening.settings);
        let options = Opts::from(OptsBuilder::from_opts(options).setup(setup));
        let (mut connection, options) = match open(&options).await {
            Err(Error::Driver(DriverError::NoClientSslFlagFromServer)) if tls == TlsMode::Preferred => {
                let options = Opts::from(OptsBuilder::from_opts(options).ssl_opts(None));
                (open(&options).await.map_err(describe)?, options)
            }
            opened => (opened.map_err(describe)?, options),
        };
        for statement in [READ_ONLY, BACKSLASH_ESCAPES] {
            connection.query_drop(statement).await.map_err(describe)?;
        }
        limit_statement_time(&mut connection).await.map_err(describe)?;
        let connection_id = connection.id();
        Ok(Self {
            connection: Mutex::new(connection),
            connection_id,
            changing_id: AtomicU32::new(NO_CONNECTION),
            options,
            is_closed: AtomicBool::new(false),
        })
    }

    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Relaxed)
    }

    pub async fn current_database(&self) -> Result<String> {
        let rows = self.rows("SELECT DATABASE()").await?;
        // NULL when the URL names no database.
        Ok(rows.first().and_then(|row| row.first().cloned()).flatten().unwrap_or_default())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        let rows = self
            .rows(&format!(
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA
                 WHERE SCHEMA_NAME NOT IN ({SYSTEM_SCHEMAS}) ORDER BY SCHEMA_NAME"
            ))
            .await?;
        rows.iter().map(|row| text(row, 0)).collect()
    }

    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let scope = if self.options.db_name().is_some() {
            "TABLE_SCHEMA = DATABASE()".to_owned()
        } else {
            format!("TABLE_SCHEMA NOT IN ({SYSTEM_SCHEMAS})")
        };
        let rows = self
            .rows(&format!(
                "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE, TABLE_ROWS FROM information_schema.TABLES
                 WHERE {scope} ORDER BY TABLE_SCHEMA, TABLE_NAME"
            ))
            .await?;
        rows.iter().map(read_relation).collect()
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let schema = quote_literal(&relation.schema);
        let name = quote_literal(&relation.name);
        let columns = self
            .rows(&format!(
                "SELECT COLUMN_NAME, COLUMN_TYPE FROM information_schema.COLUMNS
                 WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {name} ORDER BY ORDINAL_POSITION"
            ))
            .await?;
        let columns = columns.iter().map(read_column).collect::<Result<Vec<_>>>()?;
        if columns.is_empty() {
            bail!(said!(
                "%{schema}.%{relation} no longer exists or has no columns",
                schema = relation.schema,
                relation = relation.name
            ));
        }
        let key = self
            .rows(&format!(
                "SELECT s.COLUMN_NAME, c.COLUMN_TYPE
                 FROM information_schema.STATISTICS s
                 JOIN information_schema.COLUMNS c
                   ON c.TABLE_SCHEMA = s.TABLE_SCHEMA AND c.TABLE_NAME = s.TABLE_NAME
                  AND c.COLUMN_NAME = s.COLUMN_NAME
                 WHERE s.TABLE_SCHEMA = {schema} AND s.TABLE_NAME = {name} AND s.INDEX_NAME = 'PRIMARY'
                   AND c.TABLE_SCHEMA = {schema} AND c.TABLE_NAME = {name}
                 ORDER BY s.SEQ_IN_INDEX"
            ))
            .await?;
        let key = key.iter().map(read_key_column).collect::<Result<Vec<_>>>()?;
        Ok(Table { relation, columns, key })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let limit = page_rows();
        let mut rows = self.rows(&page_statement(table, selection, position, limit)).await?;
        let next = if rows.len() < limit { None } else { next_position(table, selection, position, &rows)? };
        for row in &mut rows {
            row.truncate(table.columns.len());
        }
        Ok(Page { rows, next })
    }

    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        if script::lifts_protection(statement, Engine::MySql) {
            bail!(said!("This would switch off the protection against changes"));
        }
        let mut connection = self.connection.lock().await;
        // An earlier statement can have changed it.
        connection.query_drop(READ_ONLY).await.map_err(|error| self.failed(error))?;
        let mut answer = connection.query_iter(statement).await.map_err(|error| self.failed(error))?;
        let mut result = QueryResult::default();
        while let Some(columns) = answer.columns() {
            // A later statement replaces what an earlier one returned.
            if !columns.is_empty() {
                result = empty_result(&columns);
            }
            while let Some(row) = answer.next().await.map_err(|error| self.failed(error))? {
                if result.rows.len() < max_rows {
                    result.rows.push(read_row(row));
                    continue;
                }
                result.is_cut = true;
                // The protocol sends every row before the next statement can run. Stopping the statement makes
                // that short, and when it cannot be stopped the rest is read and thrown away.
                let _ = self.stop(self.connection_id).await;
                if let Err(error) = answer.drop_result().await {
                    self.failed(error);
                }
                return Ok(result);
            }
        }
        Ok(result)
    }

    /// Runs on a connection of its own, so nothing else can write by accident meanwhile. There is no time limit,
    /// because `cancel` stops it.
    pub(in crate::db) async fn run_and_change(
        &self,
        statement: &str,
        expected_rows: Option<u64>,
        max_rows: usize,
    ) -> Result<Changed> {
        // Rows that already had the new value count too, as they did for the number that the person saw.
        let options = OptsBuilder::from_opts(self.options.clone()).client_found_rows(true);
        let mut connection = open(&options.into()).await.map_err(describe)?;
        connection.query_drop(BACKSLASH_ESCAPES).await.map_err(describe)?;
        if expected_rows.is_some() {
            connection.query_drop("START TRANSACTION READ WRITE").await.map_err(describe)?;
        }
        self.changing_id.store(connection.id(), Ordering::Relaxed);
        let changed = match connection.query_iter(statement).await {
            Ok(answer) => read_changes(answer, statement, max_rows).await,
            Err(error) => Err(error),
        };
        self.changing_id.store(NO_CONNECTION, Ordering::Relaxed);
        let changed = changed.map_err(describe)?;
        if let Some(expected) = expected_rows {
            if changed.affected_rows != Some(expected) {
                connection.query_drop("ROLLBACK").await.map_err(describe)?;
                // MyISAM tables ignore transactions, and the server then warns.
                let is_undone = connection.get_warnings() == 0;
                bail!(edit::other_row_count(expected, changed.affected_rows, is_undone));
            }
            connection.query_drop("COMMIT").await.map_err(describe)?;
        }
        // The answer to this says whether a transaction is still open.
        connection.query_drop("DO 0").await.map_err(describe)?;
        let status = connection.last_ok_packet().map(|answer| answer.status_flags());
        if status.is_some_and(|status| status.contains(StatusFlags::SERVER_STATUS_IN_TRANS)) {
            bail!(said!(
                "Nothing was changed, because the transaction was not finished. Add COMMIT at the end"
            ));
        }
        _ = connection.disconnect().await;
        Ok(changed)
    }

    pub async fn cancel(&self) -> Result<()> {
        let changing_id = self.changing_id.load(Ordering::Relaxed);
        if changing_id != NO_CONNECTION {
            self.stop(changing_id).await?;
        }
        self.stop(self.connection_id).await
    }

    async fn stop(&self, connection_id: u32) -> Result<()> {
        let mut second = open(&self.options).await.map_err(describe)?;
        second.query_drop(format!("KILL QUERY {connection_id}")).await.map_err(describe)?;
        second.disconnect().await.map_err(describe)
    }

    pub async fn access(&self, table: &Table) -> Result<Access> {
        if table.relation.kind != RelationKind::Table {
            let reason = tr!("This is a view. Its rows are changed where they are stored.");
            return Ok(Access::ReadOnly(reason));
        }
        if table.key.is_empty() {
            return Ok(Access::ReadOnly(tr!(
                "This table has no primary key, so nothing names a single row. Add one to edit it."
            )));
        }
        if let Some(column) =
            table.key.iter().find(|column| ["float", "double"].contains(&type_name(&column.data_type)))
        {
            return Ok(Access::ReadOnly(tr!(
                "Its key %{column} is a floating point number, which does not name a row exactly.",
                column = column.name
            )));
        }
        let schema = quote_literal(&table.relation.schema);
        let name = quote_literal(&table.relation.name);
        let storage = self
            .rows(&format!(
                "SELECT t.ENGINE, e.TRANSACTIONS FROM information_schema.TABLES t
                 LEFT JOIN information_schema.ENGINES e ON e.ENGINE = t.ENGINE
                 WHERE t.TABLE_SCHEMA = {schema} AND t.TABLE_NAME = {name}"
            ))
            .await?;
        let storage = storage.first().context(said!("This table no longer exists"))?;
        if storage.get(1).and_then(Option::as_deref) != Some("YES") {
            return Ok(Access::ReadOnly(tr!(
                "Its storage engine %{storage} has no transactions, so changes that fail halfway could not be undone.",
                storage = storage[0].as_deref().unwrap_or("?")
            )));
        }
        let rows = self
            .rows(&format!(
                "SELECT COLUMN_NAME, IS_NULLABLE, COLUMN_DEFAULT, EXTRA FROM information_schema.COLUMNS
                 WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {name}"
            ))
            .await?;
        let rules = table.columns.iter().map(|column| {
            let row = rows.iter().find(|row| row[0].as_ref() == Some(&column.name));
            read_rules(
                column,
                row.with_context(|| said!("The column %{column} no longer exists", column = column.name))?,
            )
        });
        Ok(Access::Editable(EditRules { columns: rules.collect::<Result<_>>()?, can_add_rows: true }))
    }

    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        let statement = edit::whole_value_statement(&MySqlSql, table, key, column)?;
        edit::read_whole_value(self.rows(&statement).await?)
    }

    /// A connection of its own to the same server, for administration and moving data. It may write.
    pub(crate) async fn open_session(&self) -> Result<Conn> {
        open(&self.options).await.map_err(describe)
    }

    /// For the tools of MySQL, which log in themselves.
    pub fn options(&self) -> &Opts {
        &self.options
    }

    /// A connection of its own for one approved change.
    pub(in crate::db) async fn changing_session(&self) -> Result<Saving> {
        // Without this a row that already has the new values does not count as changed.
        let options = OptsBuilder::from_opts(self.options.clone()).client_found_rows(true);
        let mut connection = open(&options.into()).await.map_err(describe)?;
        for statement in SAVING_SETUP {
            connection.query_drop(statement).await.map_err(describe)?;
        }
        Ok(Saving { connection })
    }

    /// Runs a simple UPDATE or DELETE and keeps the old rows. `cancel` stops it.
    pub(in crate::db) async fn run_and_keep(
        &self,
        statement: &str,
        expected_rows: Option<u64>,
        keeping: Keeping<'_>,
    ) -> Result<Option<u64>> {
        let mut session = self.changing_session().await?;
        self.changing_id.store(session.connection.id(), Ordering::Relaxed);
        let changed = undo::keeping::run_statement(&mut session, statement, expected_rows, keeping).await;
        self.changing_id.store(NO_CONNECTION, Ordering::Relaxed);
        _ = session.connection.disconnect().await;
        changed
    }

    pub(in crate::db) async fn save(
        &self,
        table: &Table,
        changes: &[Change],
        keeping: Keeping<'_>,
    ) -> Result<Vec<Option<Row>>> {
        let mut saving = self.changing_session().await?;
        let stored = edit::save_rows(&mut saving, table, changes, keeping).await?;
        _ = saving.connection.disconnect().await;
        Ok(stored)
    }

    async fn rows(&self, statement: &str) -> Result<Vec<Row>> {
        let mut connection = self.connection.lock().await;
        let rows: Vec<mysql_async::Row> =
            connection.query(statement).await.map_err(|error| self.failed(error))?;
        Ok(rows.into_iter().map(read_row).collect())
    }

    /// Remembers when the connection broke.
    fn failed(&self, error: Error) -> anyhow::Error {
        if error.is_fatal() {
            self.is_closed.store(true, Ordering::Relaxed);
        }
        describe(error)
    }
}

async fn read_changes(
    mut answer: Answer<'_, '_, TextProtocol>,
    script: &str,
    max_rows: usize,
) -> mysql_async::Result<Changed> {
    let statements = script::statements(script, Engine::MySql);
    let mut statements = statements.iter();
    let mut changed = Changed::default();
    while let Some(columns) = answer.columns() {
        let returns_rows = !columns.is_empty();
        if returns_rows {
            // A later statement replaces what an earlier one returned.
            changed.result = empty_result(&columns);
        }
        let statement = statements.next();
        if !returns_rows && statement.is_some_and(|words| script::counts_changed_rows(words, returns_rows)) {
            changed.affected_rows = Some(changed.affected_rows.unwrap_or(0) + answer.affected_rows());
        }
        // Rows past the limit are read and thrown away, because stopping here would stop later changes too.
        while let Some(row) = answer.next().await? {
            if changed.result.rows.len() < max_rows {
                changed.result.rows.push(read_row(row));
            } else {
                changed.result.is_cut = true;
            }
        }
    }
    Ok(changed)
}

fn empty_result(columns: &[mysql_async::Column]) -> QueryResult {
    QueryResult { columns: columns.iter().map(result_column).collect(), ..QueryResult::default() }
}

pub fn statements(table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    edit::statements(&MySqlSql, table, changes)
}

struct MySqlSql;

impl Dialect for MySqlSql {
    fn engine(&self) -> Engine {
        Engine::MySql
    }

    fn exact(&self, data_type: &str) -> Option<Exact> {
        Some(match type_name(data_type) {
            "float" | "double" => Exact::Float,
            _ if is_numeric(data_type) => Exact::Number,
            _ if holds_bytes(data_type) => Exact::Bytes,
            "timestamp" => Exact::Moment,
            "enum" | "set" => Exact::Choice,
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "json" | "date"
            | "datetime" | "time" | "year" | "uuid" | "inet4" | "inet6" => Exact::Text,
            _ => return None,
        })
    }

    fn exact_cell(&self, column: &str, exact: Exact) -> String {
        let name = column_name(column);
        match exact {
            // A FLOAT is shown with six digits, and as a DOUBLE with all it has.
            Exact::Float => format!("{name} + 0E0"),
            // Gives the stored seconds, whatever the time zone of the connection is.
            Exact::Moment => format!("UNIX_TIMESTAMP({name})"),
            _ => name,
        }
    }

    fn exact_size(&self, column: &str, exact: Exact) -> String {
        let name = column_name(column);
        match exact {
            Exact::Bytes => format!("2 * OCTET_LENGTH({name})"),
            Exact::Text | Exact::Choice => format!("OCTET_LENGTH({name})"),
            _ => format!("IF({name} IS NULL, 0, 20)"),
        }
    }

    /// Old rows may hold a date of zeros or the number zero, and moments are written in UTC.
    fn undo_settings(&self) -> &'static [&'static str] {
        &[
            "SET SESSION sql_mode = 'STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO'",
            "SET SESSION time_zone = '+00:00'",
        ]
    }

    fn exact_literal(&self, exact: Exact, value: &str) -> Result<String> {
        let is_number = |character: char| character.is_ascii_digit() || "+-.eE".contains(character);
        Ok(match exact {
            Exact::Number | Exact::Float | Exact::Moment
                if value.is_empty() || !value.chars().all(is_number) =>
            {
                bail!(said!("A number in the record is damaged"))
            }
            Exact::Number | Exact::Float => value.to_owned(),
            // No other moment gives zero, and this one has no other name.
            Exact::Moment if value.trim_matches(['0', '.']).is_empty() => "'0000-00-00 00:00:00'".into(),
            Exact::Moment => format!("FROM_UNIXTIME({value})"),
            Exact::Bytes => byte_literal(value).context(said!("Bytes in the record are damaged"))?,
            _ => quote_literal(value),
        })
    }

    fn identifier(&self, name: &str) -> String {
        quote_identifier(name)
    }

    fn literal(&self, column: &Column, value: &str) -> Result<String> {
        if type_name(&column.data_type) == "bit" {
            // Text would be stored as the bits of its letters.
            let number: u64 = value
                .trim()
                .parse()
                .with_context(|| said!("%{column} takes a number", column = column.name))?;
            return Ok(number.to_string());
        }
        if holds_bytes(&column.data_type) {
            return byte_literal(value).with_context(|| {
                tr!(
                    "Write bytes for %{column} as 0x followed by pairs of hexadecimal digits",
                    column = column.name
                )
            });
        }
        Ok(quote_literal(value))
    }

    fn key_literal(&self, column: &KeyColumn, value: &str) -> Result<String> {
        if holds_bytes(&column.data_type) {
            return byte_literal(value)
                .with_context(|| said!("%{column} is not a key in bytes", column = column.name));
        }
        if is_numeric(&column.data_type) {
            let value = value.trim();
            let is_number = |character: char| character.is_ascii_digit() || "+-.eE".contains(character);
            if value.is_empty() || !value.chars().all(is_number) {
                bail!(said!("%{column} takes a number", column = column.name));
            }
            // A quoted number would be compared as a float, which mixes up large ones.
            return Ok(value.to_owned());
        }
        Ok(quote_literal(value))
    }

    fn cell(&self, column: &Column, max_chars: Option<usize>) -> String {
        let name = column_name(&column.name);
        match max_chars {
            // Numbers are short, and cutting one would turn it into a string.
            Some(max_chars) if !column.is_numeric => format!("LEFT({name}, {max_chars})"),
            _ => name,
        }
    }

    fn default_row(&self) -> &'static str {
        "() VALUES ()"
    }
}

/// None when the text is not `0x` and pairs of digits.
fn byte_literal(value: &str) -> Option<String> {
    let digits = value.trim().strip_prefix("0x")?;
    let is_whole = digits.len().is_multiple_of(2) && digits.chars().all(|digit| digit.is_ascii_hexdigit());
    is_whole.then(|| format!("X'{digits}'"))
}

/// The connection that saves one set of changes.
pub(in crate::db) struct Saving {
    connection: Conn,
}

impl SqlSession for Saving {
    fn dialect(&self) -> &impl Dialect {
        &MySqlSql
    }

    async fn begin(&mut self) -> Result<()> {
        self.connection.query_drop("START TRANSACTION READ WRITE").await.map_err(describe)
    }

    async fn begin_reading(&mut self) -> Result<()> {
        self.connection.query_drop("START TRANSACTION READ ONLY").await.map_err(describe)
    }

    async fn commit(&mut self, _: &Proof<'_>) -> Result<()> {
        self.connection.query_drop("COMMIT").await.map_err(|error| {
            let is_answer = matches!(error, Error::Server(_));
            let error = describe(error);
            if is_answer { error } else { error.context(edit::OUTCOME_UNKNOWN) }
        })
    }

    async fn rollback(&mut self) -> Result<()> {
        self.connection.query_drop("ROLLBACK").await.map_err(describe)
    }

    async fn rows(&mut self, statement: &str) -> Result<Vec<Row>> {
        let rows: Vec<mysql_async::Row> = self.connection.query(statement).await.map_err(describe)?;
        Ok(rows.into_iter().map(read_row).collect())
    }

    async fn execute(&mut self, statement: &str) -> Result<u64> {
        self.connection.query_drop(statement).await.map_err(describe)?;
        Ok(self.connection.affected_rows())
    }

    async fn apply(&mut self, table: &Table, change: &Change, statement: &str) -> Result<Applied> {
        self.connection.query_drop(statement).await.map_err(describe)?;
        let new_number = self.connection.last_insert_id();
        let new_number = new_number.filter(|number| *number > 0).map(|number| number.to_string());
        Ok(Applied {
            affected_rows: self.connection.affected_rows(),
            key: key_after(table, change, new_number.as_deref()),
        })
    }
}

/// The server does not return the row it changed, so its key is worked out. None when a default other than the
/// next number decided it.
fn key_after(table: &Table, change: &Change, new_number: Option<&str>) -> Option<Vec<String>> {
    let new_value = |key: &KeyColumn| -> Option<Option<String>> {
        let is_key = |index: usize| table.columns[index].name == key.name;
        match change {
            Change::Update { cells, .. } => {
                cells.iter().find(|cell| is_key(cell.column)).map(|cell| cell.value.clone())
            }
            Change::Insert { cells } => {
                cells.iter().find(|(column, _)| is_key(*column)).map(|(_, value)| value.clone())
            }
            Change::Delete { .. } => None,
        }
    };
    let keys = table.key.iter().enumerate();
    match change {
        Change::Delete { .. } => None,
        Change::Update { row, .. } => {
            keys.map(|(place, key)| new_value(key).unwrap_or_else(|| row.key.get(place).cloned())).collect()
        }
        Change::Insert { .. } => {
            keys.map(|(_, key)| new_value(key).flatten().or_else(|| new_number.map(str::to_owned))).collect()
        }
    }
}

/// From a type such as `enum('new','it''s')`. Empty for every other type.
fn enum_values(data_type: &str) -> Vec<String> {
    let list = data_type.strip_prefix("enum('").and_then(|list| list.strip_suffix("')"));
    let values = list.into_iter().flat_map(|list| list.split("','"));
    values.map(|value| value.replace("''", "'")).collect()
}

fn read_rules(column: &Column, row: &Row) -> Result<ColumnRules> {
    const UNREADABLE_TYPES: [&str; 10] = [
        "geometry",
        "point",
        "linestring",
        "polygon",
        "multipoint",
        "multilinestring",
        "multipolygon",
        "geometrycollection",
        "geomcollection",
        "vector",
    ];
    let extra = text(row, 3)?.to_uppercase();
    let is_generated = extra.contains("VIRTUAL") || extra.contains("STORED") || extra.contains("PERSISTENT");
    let locked = if is_generated {
        Some(tr!("The server calculates this column."))
    } else if UNREADABLE_TYPES.contains(&type_name(&column.data_type)) {
        Some(tr!("This type has no text to edit. Use the query screen."))
    } else {
        None
    };
    Ok(ColumnRules {
        choices: enum_values(&column.data_type),
        locked,
        accepts_null: text(row, 1)? == "YES",
        has_default: row[2].is_some() || !extra.is_empty(),
        is_preview: false,
    })
}

fn connection_options(url: &str, password: Option<&str>) -> Result<(Opts, TlsMode)> {
    let mut url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
    let mut tls = TlsMode::Preferred;
    let mut other_options: Vec<(String, String)> = Vec::new();
    let mut files = SslOpts::default();
    let mut identity: Option<PathBuf> = None;
    let mut identity_password = String::new();
    for (name, value) in url.query_pairs() {
        match name.to_ascii_lowercase().as_str() {
            "ssl-mode" => tls = tls_mode(&value)?,
            "ssl-ca" => files = files.with_root_certs(vec![PathBuf::from(value.into_owned()).into()]),
            "sslidentity" => identity = Some(value.into_owned().into()),
            "sslpassword" => identity_password = value.into_owned(),
            _ => other_options.push((name.into_owned(), value.into_owned())),
        }
    }
    let identity = identity.map(|path| ClientIdentity::new(path.into()).with_password(identity_password));
    let files = files.with_client_identity(identity);
    url.set_query(None);
    if !other_options.is_empty() {
        url.query_pairs_mut().extend_pairs(other_options);
    }
    // The client only knows this name.
    if url.set_scheme("mysql").is_err() {
        bail!(said!("This is not a valid connection URL"));
    }
    let from_url = Opts::from_url(url.as_str()).map_err(|error| anyhow!("{error}"))?;

    let ssl = match tls {
        TlsMode::Off => None,
        TlsMode::Preferred => {
            Some(files.with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true))
        }
        TlsMode::Verified => Some(files),
    };
    let host = from_url.ip_or_hostname().trim_matches(['[', ']']).to_owned();
    let password = password.or(from_url.pass()).map(str::to_owned);
    // A local socket could belong to another server than the port, which may be a tunnel.
    let options = OptsBuilder::from_opts(from_url)
        .ip_or_hostname(host)
        .pass(password)
        .ssl_opts(ssl)
        .prefer_socket(false);
    Ok((options.into(), tls))
}

fn tls_mode(value: &str) -> Result<TlsMode> {
    Ok(match value.to_ascii_lowercase().as_str() {
        "disabled" => TlsMode::Off,
        "preferred" => TlsMode::Preferred,
        "required" | "verify_ca" | "verify_identity" => TlsMode::Verified,
        _ => bail!(said!("Swale does not know the option %{option}", option = format!("ssl-mode={value}"))),
    })
}

async fn open(options: &Opts) -> mysql_async::Result<Conn> {
    match tokio::time::timeout(CONNECT_TIMEOUT, Conn::new(options.clone())).await {
        Ok(opened) => opened,
        Err(_) => {
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, tr!("The server did not answer in time"))
                .into())
        }
    }
}

/// MySQL counts milliseconds and MariaDB seconds, each under its own name. Old servers have neither.
async fn limit_statement_time(connection: &mut Conn) -> mysql_async::Result<()> {
    let limits: Vec<(String, String)> = connection
        .query("SHOW VARIABLES WHERE Variable_name IN ('max_execution_time', 'max_statement_time')")
        .await?;
    for (name, _) in limits {
        let limit =
            if name == "max_execution_time" { time_limit_seconds() * 1_000 } else { time_limit_seconds() };
        connection.query_drop(format!("SET SESSION {name} = {limit}")).await?;
    }
    Ok(())
}

/// Says what the server said, or the innermost cause when it never answered.
pub(crate) fn describe(error: Error) -> anyhow::Error {
    if let Error::Server(answer) = error {
        return anyhow!("{}", answer.message);
    }
    anyhow!("{}", anyhow::Error::from(error).root_cause())
}

/// Selects every column cut to the cell limit, then the whole key values, which the next page starts from.
fn page_statement(table: &Table, selection: &Selection, position: &Position, limit: usize) -> String {
    let max_chars = selection.value_length.max_chars();
    let cells = table.columns.iter().map(|column| MySqlSql.cell(column, max_chars));
    let key_names: Vec<String> = table.key.iter().map(|column| column_name(&column.name)).collect();
    let selected = cells.chain(key_names.iter().cloned()).collect::<Vec<_>>().join(", ");
    let schema = quote_identifier(&table.relation.schema);
    let name = quote_identifier(&table.relation.name);

    let mut statement = format!("SELECT {selected} FROM {schema}.{name} AS t");
    let mut conditions = Vec::new();
    if !selection.filter.trim().is_empty() {
        // The line break ends a comment in the filter before it reaches the parenthesis.
        conditions.push(format!("({}\n)", selection.filter));
    }
    if let Position::AfterKey(last) = position {
        conditions.push(format!("({})", after_key(&table.key, last)));
    }
    if !conditions.is_empty() {
        statement += &format!(" WHERE {}", conditions.join(" AND "));
    }
    let mut order = Vec::new();
    if let Some(sort) = &selection.sort {
        let name = column_name(&sort.column);
        // Puts NULL last, which a descending order does by itself.
        if sort.descending {
            order.push(format!("{name} DESC"));
        } else {
            order.extend([format!("{name} IS NULL"), name]);
        }
    }
    // The key keeps rows with the same value in the same order on every page.
    // shortcut: without a key such rows may move between pages, upgrade when sorting tables without one matters.
    order.extend(key_names);
    if !order.is_empty() {
        statement += &format!(" ORDER BY {}", order.join(", "));
    }
    statement += &format!(" LIMIT {limit}");
    if let Position::Offset(skipped) = position {
        statement += &format!(" OFFSET {skipped}");
    }
    statement
}

/// `(a, b) > (1, 2)` written out, because the server does not use the index for the short form.
fn after_key(key: &[KeyColumn], last: &[String]) -> String {
    let mut alternatives = Vec::new();
    let mut same_so_far = String::new();
    for (column, value) in key.iter().zip(last) {
        let name = column_name(&column.name);
        let value = key_literal(&column.data_type, value);
        alternatives.push(format!("({same_so_far}{name} > {value})"));
        same_so_far += &format!("{name} = {value} AND ");
    }
    alternatives.join(" OR ")
}

/// A quoted number would be compared as a float, which mixes up large ones.
fn key_literal(data_type: &str, value: &str) -> String {
    if is_numeric(data_type) {
        return value.to_owned();
    }
    if holds_bytes(data_type) {
        return format!("X'{}'", value.trim_start_matches("0x"));
    }
    quote_literal(value)
}

fn next_position(
    table: &Table,
    selection: &Selection,
    current: &Position,
    rows: &[Row],
) -> Result<Option<Position>> {
    let Some(last_row) = rows.last() else { return Ok(None) };
    let is_key_resumable =
        table.key.iter().all(|column| RESUMABLE_KEY_TYPES.contains(&type_name(&column.data_type)));
    if table.key.is_empty() || !is_key_resumable || selection.sort.is_some() {
        let skipped = if let Position::Offset(skipped) = current { *skipped } else { 0 };
        return Ok(Some(Position::Offset(skipped + rows.len())));
    }
    let first_key_index = table.columns.len();
    let key = (0..table.key.len()).map(|nth| text(last_row, first_key_index + nth)).collect::<Result<_>>()?;
    Ok(Some(Position::AfterKey(key)))
}

fn column_name(name: &str) -> String {
    format!("t.{}", quote_identifier(name))
}

pub(crate) fn quote_identifier(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

pub(crate) fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "''"))
}

/// `int` for `int(10) unsigned`.
fn type_name(data_type: &str) -> &str {
    data_type.split(['(', ' ']).next().unwrap_or_default()
}

fn holds_bytes(data_type: &str) -> bool {
    let type_name = type_name(data_type);
    type_name.ends_with("binary") || type_name.ends_with("blob")
}

fn is_numeric(data_type: &str) -> bool {
    NUMERIC_TYPES.contains(&type_name(data_type))
}

fn read_relation(row: &Row) -> Result<Relation> {
    let (schema, name) = (text(row, 0)?, text(row, 1)?);
    let kind = if text(row, 2)?.contains("VIEW") { RelationKind::View } else { RelationKind::Table };
    let estimated_rows = row.get(3).and_then(Option::as_ref).and_then(|count| count.parse().ok());
    let id = format!("{}.{}", quote_identifier(&schema), quote_identifier(&name));
    Ok(Relation { id, schema, name, kind, estimated_rows })
}

fn read_column(row: &Row) -> Result<Column> {
    let data_type = text(row, 1)?;
    Ok(Column { name: text(row, 0)?, is_numeric: is_numeric(&data_type), data_type })
}

fn read_key_column(row: &Row) -> Result<KeyColumn> {
    Ok(KeyColumn { name: text(row, 0)?, data_type: text(row, 1)? })
}

fn result_column(column: &mysql_async::Column) -> Column {
    Column {
        name: column.name_str().into_owned(),
        data_type: String::new(),
        is_numeric: column.column_type().is_numeric_type(),
    }
}

pub(crate) fn read_row(row: mysql_async::Row) -> Row {
    let columns = row.columns();
    let values = row.unwrap_raw();
    columns.iter().zip(values).map(|(column, value)| read_cell(column, value?)).collect()
}

fn read_cell(column: &mysql_async::Column, value: Value) -> Option<String> {
    match value {
        Value::NULL => None,
        Value::Bytes(bytes) if column.column_type() == ColumnType::MYSQL_TYPE_BIT => {
            // At most 64 bits, highest first.
            Some(bytes.iter().fold(0u64, |bits, byte| (bits << 8) | u64::from(*byte)).to_string())
        }
        Value::Bytes(bytes) if is_binary(column) => Some(hex(&bytes)),
        Value::Bytes(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        other => Some(other.as_sql(false)),
    }
}

/// The name of the type that a column of a query has.
pub(crate) fn type_of_result(column: &mysql_async::Column) -> &'static str {
    match column.column_type() {
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => "decimal",
        ColumnType::MYSQL_TYPE_TINY
        | ColumnType::MYSQL_TYPE_SHORT
        | ColumnType::MYSQL_TYPE_INT24
        | ColumnType::MYSQL_TYPE_LONG
        | ColumnType::MYSQL_TYPE_YEAR => "bigint",
        ColumnType::MYSQL_TYPE_LONGLONG | ColumnType::MYSQL_TYPE_BIT => "bigint unsigned",
        ColumnType::MYSQL_TYPE_FLOAT | ColumnType::MYSQL_TYPE_DOUBLE => "double",
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => "date",
        ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 => "time",
        ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 => "datetime(6)",
        ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 => "timestamp(6)",
        ColumnType::MYSQL_TYPE_JSON => "json",
        _ if is_binary(column) => "longblob",
        _ => "longtext",
    }
}

/// Dates and numbers also claim the binary character set, so the type has to be one that holds bytes.
fn is_binary(column: &mysql_async::Column) -> bool {
    const BINARY_CHARACTER_SET: u16 = 63;
    let column_type = column.column_type();
    let holds_bytes =
        column_type.is_character_type() || column_type.is_geometry_type() || column_type.is_vector_type();
    column.character_set() == BINARY_CHARACTER_SET && holds_bytes
}

fn hex(bytes: &[u8]) -> String {
    let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("0x{digits}")
}

fn text(row: &Row, index: usize) -> Result<String> {
    row.get(index).cloned().flatten().context(said!("The server left out a value it always sends"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_values_of_an_enum() {
        assert_eq!(enum_values("enum('new','it''s','')"), ["new", "it's", ""]);
        assert!(enum_values("set('a','b')").is_empty() && enum_values("int").is_empty());
    }

    fn key_column(name: &str, data_type: &str) -> KeyColumn {
        KeyColumn { name: name.into(), data_type: data_type.into() }
    }

    #[test]
    fn quotes_cannot_end_the_name_or_value_early() {
        assert_eq!(quote_identifier("a`b"), "`a``b`");
        assert_eq!(quote_literal("O'Brien"), "'O''Brien'");
        assert_eq!(quote_literal(r"\'; drop"), r"'\\''; drop'");
    }

    #[test]
    fn a_filter_cannot_swallow_the_rest_of_the_statement() {
        let relation = Relation {
            id: "1".into(),
            schema: "shop".into(),
            name: "orders".into(),
            kind: RelationKind::Table,
            estimated_rows: None,
        };
        let table = Table { relation, columns: vec![], key: vec![key_column("id", "int unsigned")] };
        let selection = Selection { filter: "a OR b -- note".into(), ..Selection::default() };
        let statement = page_statement(&table, &selection, &Position::AfterKey(vec!["7".into()]), 200);
        assert!(statement.contains("WHERE (a OR b -- note\n) AND ((t.`id` > 7)) ORDER BY"), "{statement}");
    }

    #[test]
    fn a_composite_key_continues_after_its_last_row() {
        let key = [key_column("region", "varchar(20)"), key_column("id", "binary(2)")];
        let condition = after_key(&key, &["eu".into(), "0x00ff".into()]);
        assert_eq!(condition, "(t.`region` > 'eu') OR (t.`region` = 'eu' AND t.`id` > X'00ff')");
    }

    #[test]
    fn values_take_the_form_their_type_needs() {
        let literal = |data_type: &str, value: &str| {
            let column = Column { name: "c".into(), data_type: data_type.into(), is_numeric: false };
            MySqlSql.literal(&column, value)
        };
        assert_eq!(literal("bit(4)", "5").unwrap(), "5");
        assert_eq!(literal("blob", "0x00fF").unwrap(), "X'00fF'");
        assert_eq!(literal("bigint", "9007199254740993").unwrap(), "'9007199254740993'");
        for (data_type, value) in [("bit(4)", "1 OR 1"), ("blob", "hello"), ("binary(2)", "0x123")] {
            assert!(literal(data_type, value).is_err(), "{data_type} {value}");
        }
        assert!(MySqlSql.key_literal(&key_column("id", "int"), "1 OR 1").is_err());
    }

    #[test]
    fn required_tls_verifies_the_certificate() {
        let (options, tls) =
            connection_options("mariadb://me@db.example/shop?ssl-mode=REQUIRED", Some("p@ss")).unwrap();
        assert_eq!(tls, TlsMode::Verified);
        assert_eq!(options.ssl_opts(), Some(&SslOpts::default()));
        assert_eq!((options.pass(), options.db_name()), (Some("p@ss"), Some("shop")));
        assert!(connection_options("mysql://db.example?ssl-mode=maybe", None).is_err());
    }
}
