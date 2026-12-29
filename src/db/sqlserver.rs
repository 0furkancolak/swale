//! SQL Server and Azure SQL. Values arrive typed, so a page asks the server for text and only a typed query is
//! turned into text here.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::TryStreamExt as _;
use tiberius::{
    AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, FromSql as _, QueryItem,
    error::{Error, IoErrorKind},
    numeric::Numeric,
    time::time::{OffsetDateTime, PrimitiveDateTime, Time},
};
use tokio::{
    net::TcpStream,
    sync::{Mutex, Notify},
    time::timeout,
};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt as _};

use super::{
    Column, Engine, KeyColumn, Page, Position, QueryResult, Relation, RelationKind, Row, Selection, Table,
};
use crate::connection_url;
use crate::settings::{page_rows, time_limit};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The server has no session that only reads. Every statement therefore runs in a transaction, which starts by
/// itself and is always undone. Waiting for a lock ends before the statement's time is up.
const SESSION_SETUP: &str =
    "SET ANSI_NULLS, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT, CONCAT_NULL_YIELDS_NULL,
    QUOTED_IDENTIFIER, IMPLICIT_TRANSACTIONS ON;
    SET LOCK_TIMEOUT 20000";
const UNDO: &str = "IF @@TRANCOUNT > 0 ROLLBACK";

/// A statement has to begin with one of these, because any other first word may be the name of a procedure.
const READING_STARTS: [&str; 5] = ["SELECT", "WITH", "DECLARE", "SET", "IF"];
/// All of them are reserved, so a column of that name is always quoted. Most would be undone, but these are
/// refused before they reach the server. The last ones would leave the transaction or the database.
const WRITING_WORDS: [&str; 31] = [
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "TRUNCATE",
    "INTO",
    "CREATE",
    "ALTER",
    "DROP",
    "EXEC",
    "EXECUTE",
    "GRANT",
    "REVOKE",
    "DENY",
    "COMMIT",
    "BACKUP",
    "RESTORE",
    "DBCC",
    "KILL",
    "SHUTDOWN",
    "RECONFIGURE",
    "CHECKPOINT",
    "BULK",
    "WRITETEXT",
    "UPDATETEXT",
    "OPENROWSET",
    "OPENQUERY",
    "OPENDATASOURCE",
    "IMPLICIT_TRANSACTIONS",
    "ANSI_DEFAULTS",
    "USE",
];

/// The type of a column as one would declare it. Reads `c` from sys.columns or a view with the same columns.
const DECLARED_TYPE: &str = "CASE
        WHEN y.name IN ('char', 'varchar', 'binary', 'varbinary') THEN CONCAT(y.name, '(',
            CASE c.max_length WHEN -1 THEN 'max' ELSE CONVERT(varchar(10), c.max_length) END, ')')
        WHEN y.name IN ('nchar', 'nvarchar') THEN CONCAT(y.name, '(',
            CASE c.max_length WHEN -1 THEN 'max' ELSE CONVERT(varchar(10), c.max_length / 2) END, ')')
        WHEN y.name IN ('decimal', 'numeric') THEN CONCAT(y.name, '(', c.precision, ', ', c.scale, ')')
        WHEN y.name IN ('datetime2', 'datetimeoffset', 'time') THEN CONCAT(y.name, '(', c.scale, ')')
        ELSE y.name END";
/// An alias type counts as the type it stands for. Types such as geography share one system type and stand for
/// themselves.
const JOIN_TYPE: &str = "JOIN sys.types y ON y.user_type_id =
        CASE c.system_type_id WHEN 240 THEN c.user_type_id ELSE c.system_type_id END";

const NUMERIC_TYPES: [&str; 11] = [
    "tinyint",
    "smallint",
    "int",
    "bigint",
    "bit",
    "decimal",
    "numeric",
    "money",
    "smallmoney",
    "float",
    "real",
];

/// Types whose text names exactly one value and that compare. A float is not among them, because it is rounded.
const RESUMABLE_KEY_TYPES: [&str; 22] = [
    "tinyint",
    "smallint",
    "int",
    "bigint",
    "bit",
    "decimal",
    "numeric",
    "money",
    "smallmoney",
    "char",
    "varchar",
    "nchar",
    "nvarchar",
    "uniqueidentifier",
    "date",
    "time",
    "datetime",
    "smalldatetime",
    "datetime2",
    "datetimeoffset",
    "binary",
    "varbinary",
];

pub struct SqlServer {
    client: Mutex<Connection>,
    /// Wakes whoever waits for an answer, and stays silent when nobody does.
    stop: Notify,
    is_closed: AtomicBool,
}

type Connection = Client<Compat<TcpStream>>;

/// How waiting for an answer ended.
enum Outcome {
    Answered(tiberius::Result<QueryResult>),
    Cancelled,
    TimedOut,
}

impl SqlServer {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let (config, host, port) = connection_config(url, password)?;
        let opened = timeout(CONNECT_TIMEOUT, open(config, host, port)).await;
        let mut client =
            opened.map_err(|_| anyhow!(said!("The server did not answer in time")))?.map_err(describe)?;
        execute(&mut client, SESSION_SETUP).await.map_err(describe)?;
        Ok(Self { client: Mutex::new(client), stop: Notify::new(), is_closed: AtomicBool::new(false) })
    }

    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Relaxed)
    }

    pub async fn current_database(&self) -> Result<String> {
        let rows = self.rows("SELECT DB_NAME()").await?;
        text(rows.first().context(said!("The server did not name the database"))?, 0)
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        // The first four belong to the server.
        let rows = self
            .rows(
                "SELECT name FROM sys.databases
                 WHERE HAS_DBACCESS(name) = 1 AND (database_id > 4 OR name = DB_NAME()) ORDER BY name",
            )
            .await?;
        rows.iter().map(|row| text(row, 0)).collect()
    }

    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let rows = self
            .rows(
                "SELECT o.object_id, s.name, o.name, o.type,
                        (SELECT SUM(p.rows) FROM sys.partitions p
                         WHERE p.object_id = o.object_id AND p.index_id IN (0, 1))
                 FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id
                 WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0
                 ORDER BY s.name, o.name",
            )
            .await?;
        rows.iter().map(read_relation).collect()
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let object_id: i32 = relation.id.parse()?;
        let columns = self
            .rows(&format!(
                "SELECT c.name, {DECLARED_TYPE} FROM sys.columns c {JOIN_TYPE}
                 WHERE c.object_id = {object_id} ORDER BY c.column_id"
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
                "SELECT c.name, {DECLARED_TYPE}
                 FROM sys.indexes i
                 JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id
                 JOIN sys.columns c ON c.object_id = k.object_id AND c.column_id = k.column_id
                 {JOIN_TYPE}
                 WHERE i.object_id = {object_id} AND i.is_primary_key = 1 AND k.key_ordinal > 0
                 ORDER BY k.key_ordinal"
            ))
            .await?;
        let key = key.iter().map(read_key_column).collect::<Result<Vec<_>>>()?;
        Ok(Table { relation, columns, key })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let limit = page_rows();
        check_has_no_writing_words(&selection.filter)?;
        let mut rows = self.rows(&page_statement(table, selection, position, limit)).await?;
        let next = if rows.len() < limit { None } else { next_position(table, selection, position, &rows)? };
        for row in &mut rows {
            row.truncate(table.columns.len());
        }
        Ok(Page { rows, next })
    }

    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        check_reads_only(statement)?;
        self.read(statement, max_rows).await
    }

    pub async fn cancel(&self) -> Result<()> {
        self.stop.notify_waiters();
        Ok(())
    }

    async fn rows(&self, statement: &str) -> Result<Vec<Row>> {
        Ok(self.read(statement, usize::MAX).await?.rows)
    }

    async fn read(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        let mut client = self.client.lock().await;
        let outcome = tokio::select! {
            answer = read_answer(&mut client, statement, max_rows) => Outcome::Answered(answer),
            () = self.stop.notified() => Outcome::Cancelled,
            () = tokio::time::sleep(time_limit()) => Outcome::TimedOut,
        };
        let has_read_everything = match &outcome {
            Outcome::Answered(Ok(result)) => !result.is_cut,
            Outcome::Answered(Err(_)) => true,
            Outcome::Cancelled | Outcome::TimedOut => false,
        };
        let is_usable = async {
            if !has_read_everything {
                client.cancel_query().await?;
            }
            execute(&mut client, UNDO).await
        };
        if !matches!(timeout(CONNECT_TIMEOUT, is_usable).await, Ok(Ok(()))) {
            self.is_closed.store(true, Ordering::Relaxed);
        }
        match outcome {
            Outcome::Answered(answer) => answer.map_err(describe),
            Outcome::Cancelled => bail!(said!("The statement was cancelled")),
            Outcome::TimedOut => {
                bail!(said!(
                    "The statement took longer than %{seconds} seconds",
                    seconds = time_limit().as_secs()
                ))
            }
        }
    }
}

/// The configuration, with the host and port to connect to.
fn connection_config(url: &str, password: Option<&str>) -> Result<(Config, String, u16)> {
    let pasted = connection_url::parse(url).context(said!("This is not a valid connection URL"))?;
    let url = pasted.url;
    let password = password.map(str::to_owned).or(pasted.password).unwrap_or_default();
    let host = url.host.trim_matches(['[', ']']).to_owned();
    let mut config = Config::new();
    config.host(&host);
    config.application_name("Swale");
    config.authentication(AuthMethod::sql_server(&url.user, password));
    if !url.database.is_empty() {
        config.database(&url.database);
    }
    if url.requires_tls {
        config.encryption(EncryptionLevel::Required);
    } else {
        // It may continue without TLS at all, so refusing a certificate would not protect anything.
        config.encryption(EncryptionLevel::On);
        config.trust_cert();
    }
    if let Some((name, value)) = url.other_options.first() {
        bail!(said!("Swale does not know the option %{option}", option = format!("{name}={value}")));
    }
    Ok((config, host, url.port.unwrap_or(Engine::SqlServer.default_port())))
}

/// Azure answers the first login with the address of the machine that holds the database.
async fn open(mut config: Config, host: String, port: u16) -> tiberius::Result<Connection> {
    match open_at(config.clone(), &host, port).await {
        Err(Error::Routing { host, port }) => {
            config.host(&host);
            open_at(config, &host, port).await
        }
        opened => opened,
    }
}

async fn open_at(config: Config, host: &str, port: u16) -> tiberius::Result<Connection> {
    let stream = TcpStream::connect((host, port)).await?;
    stream.set_nodelay(true)?;
    Client::connect(config, stream.compat_write()).await
}

async fn execute(client: &mut Connection, statement: &str) -> tiberius::Result<()> {
    client.simple_query(statement).await?.into_results().await.map(drop)
}

/// Stops reading at `max_rows`, which leaves the rest of the answer on its way.
async fn read_answer(
    client: &mut Connection,
    statement: &str,
    max_rows: usize,
) -> tiberius::Result<QueryResult> {
    let mut answer = client.simple_query(statement).await?;
    let mut result = QueryResult::default();
    while let Some(item) = answer.try_next().await? {
        match item {
            // A later statement replaces what an earlier one returned.
            QueryItem::Metadata(metadata) => {
                let columns = metadata.columns().iter().map(result_column);
                result = QueryResult { columns: columns.collect(), ..QueryResult::default() };
            }
            QueryItem::Row(row) if result.rows.len() < max_rows => {
                result.rows.push(row.into_iter().map(read_cell).collect::<tiberius::Result<_>>()?);
            }
            QueryItem::Row(_) => {
                result.is_cut = true;
                break;
            }
        }
    }
    Ok(result)
}

/// Says what the server said, without the numbers around it.
fn describe(error: Error) -> anyhow::Error {
    match error {
        Error::Server(answer) => anyhow!("{}", answer.message()),
        Error::Io { kind: IoErrorKind::UnexpectedEof, .. } => {
            anyhow!(said!("The server closed the connection"))
        }
        Error::Io { message, .. } => anyhow!("{message}"),
        other => anyhow!("{other}"),
    }
}

fn check_reads_only(statement: &str) -> Result<()> {
    check_has_no_writing_words(statement)?;
    let words = words(statement)?;
    if !words.first().is_some_and(|first| READING_STARTS.contains(&first.as_str())) {
        bail!(said!(
            "Swale only runs statements that read, starting with %{words}",
            words = READING_STARTS.join(", ")
        ));
    }
    Ok(())
}

fn check_has_no_writing_words(text: &str) -> Result<()> {
    match words(text)?.into_iter().find(|word| WRITING_WORDS.contains(&word.as_str())) {
        Some(word) => {
            bail!(said!("Swale only runs statements that read, and this one contains %{word}", word))
        }
        None => Ok(()),
    }
}

/// The words outside of strings, quoted names and comments, in uppercase.
fn words(text: &str) -> Result<Vec<String>> {
    let is_word_character = |character: char| character.is_alphanumeric() || "_@#$".contains(character);
    let mut words = Vec::new();
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        if rest.starts_with("--") {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
        } else if rest.starts_with("/*") {
            rest = after_comment(rest).context("A comment does not end")?;
        } else if let Some(end_mark) = match character {
            '\'' | '"' => Some(character),
            '[' => Some(']'),
            _ => None,
        } {
            // A doubled mark inside looks like two strings in a row, which ends at the same place.
            let content = &rest[1..];
            let end = content.find(end_mark).context("A string or a quoted name does not end")?;
            rest = &content[end + 1..];
        } else if is_word_character(character) {
            let after = rest.trim_start_matches(is_word_character);
            words.push(rest[..rest.len() - after.len()].to_uppercase());
            rest = after;
        } else {
            rest = &rest[character.len_utf8()..];
        }
    }
    Ok(words)
}

/// Comments may contain comments here.
fn after_comment(text: &str) -> Option<&str> {
    let mut depth = 0;
    let mut rest = text;
    loop {
        if let Some(inside) = rest.strip_prefix("/*") {
            depth += 1;
            rest = inside;
        } else if let Some(outside) = rest.strip_prefix("*/") {
            depth -= 1;
            rest = outside;
            if depth == 0 {
                return Some(rest);
            }
        } else {
            rest = &rest[rest.chars().next()?.len_utf8()..];
        }
    }
}

/// Selects every column cut to the cell limit, then the whole key values, which the next page starts from.
fn page_statement(table: &Table, selection: &Selection, position: &Position, limit: usize) -> String {
    let max_chars = selection.value_length.max_chars();
    let cells = table.columns.iter().map(|column| cell(&column.name, &column.data_type, max_chars));
    let key_names: Vec<String> = table.key.iter().map(|column| column_name(&column.name)).collect();
    let key_values = table.key.iter().map(|column| whole_text(&column.name, &column.data_type));
    let selected = cells.chain(key_values).collect::<Vec<_>>().join(", ");
    let schema = quote_identifier(&table.relation.schema);
    let name = quote_identifier(&table.relation.name);

    let mut statement = format!("SELECT {selected} FROM {schema}.{name} AS t");
    let mut conditions = Vec::new();
    if !selection.filter.trim().is_empty() {
        // The line break ends a comment in the filter before it reaches the parenthesis.
        conditions.push(format!("({}\n)", selection.filter));
    }
    if let Position::AfterKey(last) = position {
        conditions.push(after_key(&table.key, last));
    }
    if !conditions.is_empty() {
        statement += &format!(" WHERE {}", conditions.join(" AND "));
    }
    let mut order = Vec::new();
    if let Some(sort) = &selection.sort {
        let name = column_name(&sort.column);
        let direction = if sort.descending { "DESC" } else { "ASC" };
        // Puts NULL last, which a descending order does by itself.
        if !sort.descending {
            order.push(format!("CASE WHEN {name} IS NULL THEN 1 ELSE 0 END"));
        }
        order.push(format!("{name} {direction}"));
    }
    // The key keeps rows with the same value in the same order on every page.
    // shortcut: without a key such rows may move between pages, upgrade when sorting tables without one matters.
    let is_sorted_by =
        |name: &String| selection.sort.as_ref().is_some_and(|sort| *name == column_name(&sort.column));
    order.extend(key_names.into_iter().filter(|name| !is_sorted_by(name)));
    if order.is_empty() {
        // The server insists on an order, and this one leaves the rows as they are stored.
        order.push("(SELECT NULL)".to_owned());
    }
    let skipped = if let Position::Offset(skipped) = position { *skipped } else { 0 };
    statement +=
        &format!(" ORDER BY {} OFFSET {skipped} ROWS FETCH NEXT {limit} ROWS ONLY", order.join(", "));
    if table.key.is_empty() {
        // Several threads would return the rows in another order every time.
        statement += " OPTION (MAXDOP 1)";
    }
    statement
}

/// `(a, b) > (1, 2)` written out, because the server does not know the short form.
fn after_key(key: &[KeyColumn], last: &[String]) -> String {
    let mut alternatives = Vec::new();
    let mut same_so_far = String::new();
    for (column, value) in key.iter().zip(last) {
        let name = column_name(&column.name);
        let value = key_literal(&column.data_type, value);
        alternatives.push(format!("({same_so_far}{name} > {value})"));
        same_so_far += &format!("{name} = {value} AND ");
    }
    let condition = format!("({})", alternatives.join(" OR "));
    match (key, last) {
        // Says the obvious, so the server starts at the right place in the index.
        ([first, _, ..], [value, ..]) => {
            format!(
                "{} >= {} AND {condition}",
                column_name(&first.name),
                key_literal(&first.data_type, value)
            )
        }
        _ => condition,
    }
}

/// Converted to the type of the column, because the server would otherwise convert the column and not use its
/// index.
fn key_literal(data_type: &str, value: &str) -> String {
    let style = style(data_type).map(|style| format!(", {style}")).unwrap_or_default();
    format!("CONVERT({data_type}, N'{}'{style})", value.replace('\'', "''"))
}

fn cell(name: &str, data_type: &str, max_chars: Option<usize>) -> String {
    // Written here, because the server rounds them to six digits.
    if matches!(type_name(data_type), "float" | "real") {
        return column_name(name);
    }
    let Some(limit) = max_chars else { return whole_text(name, data_type) };
    match type_name(data_type) {
        // Every byte becomes two digits, so half as many are enough.
        "binary" | "varbinary" | "image" | "timestamp" => {
            let start = format!("SUBSTRING({}, 1, {})", column_name(name), limit / 2 + 1);
            format!("LEFT(CONVERT(varchar(max), CONVERT(varbinary(max), {start}), 1), {limit})")
        }
        _ => format!("LEFT({}, {limit})", whole_text(name, data_type)),
    }
}

fn whole_text(name: &str, data_type: &str) -> String {
    let column = column_name(name);
    match type_name(data_type) {
        "geography" | "geometry" | "hierarchyid" => format!("{column}.ToString()"),
        "sql_variant" => format!("CONVERT(nvarchar(4000), {column})"),
        _ => match style(data_type) {
            Some(style) => format!("CONVERT(nvarchar(max), {column}, {style})"),
            None => format!("CONVERT(nvarchar(max), {column})"),
        },
    }
}

/// The number that makes CONVERT write a value without losing any of it.
fn style(data_type: &str) -> Option<u8> {
    match type_name(data_type) {
        "date" | "time" | "datetime" | "smalldatetime" | "datetime2" | "datetimeoffset" => Some(121),
        "money" | "smallmoney" => Some(2),
        "binary" | "varbinary" => Some(1),
        _ => None,
    }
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

fn quote_identifier(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

/// `nvarchar` for `nvarchar(20)`.
fn type_name(data_type: &str) -> &str {
    data_type.split('(').next().unwrap_or_default()
}

fn read_relation(row: &Row) -> Result<Relation> {
    let kind = if text(row, 3)?.trim() == "V" { RelationKind::View } else { RelationKind::Table };
    let estimated_rows = row.get(4).and_then(Option::as_ref).and_then(|count| count.parse().ok());
    Ok(Relation { id: text(row, 0)?, schema: text(row, 1)?, name: text(row, 2)?, kind, estimated_rows })
}

fn read_column(row: &Row) -> Result<Column> {
    let data_type = text(row, 1)?;
    Ok(Column { name: text(row, 0)?, is_numeric: NUMERIC_TYPES.contains(&type_name(&data_type)), data_type })
}

fn read_key_column(row: &Row) -> Result<KeyColumn> {
    Ok(KeyColumn { name: text(row, 0)?, data_type: text(row, 1)? })
}

fn result_column(column: &tiberius::Column) -> Column {
    let is_numeric = matches!(
        column.column_type(),
        ColumnType::Int1
            | ColumnType::Int2
            | ColumnType::Int4
            | ColumnType::Int8
            | ColumnType::Intn
            | ColumnType::Float4
            | ColumnType::Float8
            | ColumnType::Floatn
            | ColumnType::Money
            | ColumnType::Money4
            | ColumnType::Decimaln
            | ColumnType::Numericn
    );
    Column { name: column.name().to_owned(), data_type: String::new(), is_numeric }
}

fn read_cell(value: ColumnData<'static>) -> tiberius::Result<Option<String>> {
    Ok(match value {
        ColumnData::U8(number) => number.map(|number| number.to_string()),
        ColumnData::I16(number) => number.map(|number| number.to_string()),
        ColumnData::I32(number) => number.map(|number| number.to_string()),
        ColumnData::I64(number) => number.map(|number| number.to_string()),
        ColumnData::F32(number) => number.map(|number| number.to_string()),
        ColumnData::F64(number) => number.map(|number| number.to_string()),
        ColumnData::Bit(bit) => bit.map(|bit| u8::from(bit).to_string()),
        ColumnData::Numeric(number) => number.map(write_decimal),
        ColumnData::String(text) => text.map(|text| text.into_owned()),
        ColumnData::Xml(xml) => xml.map(|xml| xml.to_string()),
        ColumnData::Guid(id) => id.map(|id| id.to_string().to_uppercase()),
        ColumnData::Binary(bytes) => bytes.map(|bytes| {
            let digits: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
            format!("0x{digits}")
        }),
        ColumnData::Date(_) => tiberius::time::time::Date::from_sql(&value)?.map(|date| date.to_string()),
        ColumnData::Time(_) => Time::from_sql(&value)?.map(write_time),
        ColumnData::DateTimeOffset(_) => OffsetDateTime::from_sql(&value)?.map(|moment| {
            let (hours, minutes, _) = moment.offset().as_hms();
            let sign = if moment.offset().is_negative() { '-' } else { '+' };
            let offset = format!("{sign}{:02}:{:02}", hours.unsigned_abs(), minutes.unsigned_abs());
            format!("{} {} {offset}", moment.date(), write_time(moment.time()))
        }),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            PrimitiveDateTime::from_sql(&value)?
                .map(|moment| format!("{} {}", moment.date(), write_time(moment.time())))
        }
    })
}

/// Down to 100 nanoseconds, which is as fine as the server measures.
fn write_time(time: Time) -> String {
    let fraction = time.nanosecond() / 100;
    format!("{:02}:{:02}:{:02}.{fraction:07}", time.hour(), time.minute(), time.second())
}

fn write_decimal(number: Numeric) -> String {
    let scale = usize::from(number.scale());
    let sign = if number.value() < 0 { "-" } else { "" };
    let digits = format!("{:0>width$}", number.value().unsigned_abs(), width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    let point = if scale == 0 { "" } else { "." };
    format!("{sign}{whole}{point}{fraction}")
}

fn text(row: &Row, index: usize) -> Result<String> {
    row.get(index).cloned().flatten().context(said!("The server left out a value it always sends"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_statements_that_read_go_out() {
        for statement in [
            "SELECT 'delete', [update], \"drop\" FROM a -- insert",
            "/* a /* nested */ exec */ with x as (select 1 a) select * from x",
            "select a.updated, deleted_at from a",
            "SELECT 'it''s', [a]]b] FROM a",
        ] {
            check_reads_only(statement).unwrap();
        }
        for statement in [
            "",
            "sp_who",
            "SELECT * INTO b FROM a",
            "SELECT 1; DELETE FROM a",
            "SET ANSI_DEFAULTS OFF",
            "/* a /* b */ */ exec sp_who",
            "SELECT 1 /* */ ; commit",
            "SELECT '--' ; DROP TABLE a",
            "SELECT ''' ; ' ; DROP TABLE a",
            "WITH x AS (SELECT 1 a) DELETE FROM x",
            "SELECT * FROM OPENQUERY(other, 'DELETE FROM a')",
            "SELECT 'open",
        ] {
            assert!(check_reads_only(statement).is_err(), "{statement}");
        }
        assert!(check_has_no_writing_words("1 = 1); DELETE FROM a; --").is_err());
    }

    #[test]
    fn a_composite_key_continues_after_its_last_row() {
        let key_column =
            |name: &str, data_type: &str| KeyColumn { name: name.into(), data_type: data_type.into() };
        let key = [key_column("region", "varchar(20)"), key_column("at", "datetime")];
        let condition = after_key(&key, &["O'x".into(), "2026-01-02 03:04:05.007".into()]);
        let (region, at) =
            ("CONVERT(varchar(20), N'O''x')", "CONVERT(datetime, N'2026-01-02 03:04:05.007', 121)");
        assert_eq!(
            condition,
            format!(
                "t.[region] >= {region} AND ((t.[region] > {region}) OR (t.[region] = {region} AND t.[at] > {at}))"
            )
        );
    }

    #[test]
    fn decimals_keep_every_digit() {
        for (value, scale, expected) in [(-5, 1, "-0.5"), (100, 2, "1.00"), (7, 0, "7"), (0, 3, "0.000")] {
            assert_eq!(write_decimal(Numeric::new_with_scale(value, scale)), expected);
        }
    }
}
