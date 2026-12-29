//! ClickHouse over HTTP. Every request stands alone, so there is no connection that could break.

use std::{
    hash::{BuildHasher as _, Hasher as _, RandomState},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::{Client, RequestBuilder, Response, redirect};
use serde_json::Value;
use url::Url;

use super::{
    Column, MAX_CELL_CHARS, Page, Position, QueryResult, Relation, RelationKind, Row, Selection, Table,
    edit::Changed,
};
use crate::settings::{page_rows, time_limit_seconds};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_TLS_PORT: u16 = 8443;

/// One JSON array per line: the names, the types, then the rows.
const FORMAT: &str = "JSONCompactEachRowWithNamesAndTypes";

const HIDDEN_DATABASES: &str = "'system', 'information_schema', 'INFORMATION_SCHEMA'";

/// For every request except a change that the person asked for.
const READ_ONLY_SETTINGS: [(&str, &str); 2] =
    [("readonly", "2"), ("cancel_http_readonly_queries_on_client_close", "1")];

/// Quoted numbers keep all their digits. An error halfway through an answer must not look like one more row, which
/// is what it does by default.
const SETTINGS: [(&str, &str); 4] = [
    ("http_write_exception_in_output_format", "0"),
    ("output_format_json_quote_64bit_integers", "1"),
    ("output_format_json_quote_decimals", "1"),
    ("output_format_json_quote_denormals", "1"),
];

/// Rows without a complete order come back in the same order every time only from a single thread.
/// shortcut: slower for filters that match little, upgrade when filtering large tables gets slow.
const STABLE_ORDER: (&str, &str) = ("max_threads", "1");

/// What the server answers to a login that is read only by itself and so may not change any setting.
const SETTING_REFUSED: &str = "(READONLY)";

pub struct ClickHouse {
    client: Client,
    endpoint: Endpoint,
    current_database: String,
    /// Starts the id of every query of this connection, so `cancel` finds them.
    query_id_prefix: String,
    query_count: AtomicU64,
    /// shortcut: without settings, an error halfway through an answer with one column shows as its last row,
    /// upgrade when read-only logins run long queries.
    accepts_settings: bool,
}

/// What the connection URL says.
#[derive(Debug, PartialEq, Eq)]
struct Endpoint {
    url: Url,
    user: String,
    password: Option<String>,
    database: Option<String>,
}

impl ClickHouse {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let endpoint = read_url(url, password)?;
        // A redirect could lead the password somewhere else.
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(describe)?;
        let query_id_prefix = format!("swale-{:016x}-", RandomState::new().build_hasher().finish());
        let mut server = Self {
            client,
            endpoint,
            current_database: String::new(),
            query_id_prefix,
            query_count: AtomicU64::new(0),
            accepts_settings: true,
        };
        const NAME_DATABASE: &str = "SELECT currentDatabase()";
        let rows = match server.rows(NAME_DATABASE).await {
            Err(error) if error.to_string().contains(SETTING_REFUSED) => {
                server.accepts_settings = false;
                server.rows(NAME_DATABASE).await?
            }
            answer => answer?,
        };
        server.current_database =
            text(rows.first().context(said!("The server did not name the database"))?, 0)?;
        Ok(server)
    }

    pub fn is_closed(&self) -> bool {
        false
    }

    pub async fn current_database(&self) -> Result<String> {
        Ok(self.current_database.clone())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        let rows = self
            .rows(&format!(
                "SELECT name FROM system.databases WHERE name NOT IN ({HIDDEN_DATABASES}) ORDER BY name"
            ))
            .await?;
        rows.iter().map(|row| text(row, 0)).collect()
    }

    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let scope = match &self.endpoint.database {
            Some(database) => format!("database = {}", quote_literal(database)),
            None => format!("database NOT IN ({HIDDEN_DATABASES})"),
        };
        let rows = self
            .rows(&format!(
                "SELECT database, name, engine, total_rows FROM system.tables
                 WHERE {scope} AND NOT is_temporary ORDER BY database, name"
            ))
            .await?;
        rows.iter().map(read_relation).collect()
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        // An ephemeral column only exists while a row is inserted.
        let columns = self
            .rows(&format!(
                "SELECT name, type FROM system.columns
                 WHERE database = {} AND table = {} AND default_kind != 'EPHEMERAL' ORDER BY position",
                quote_literal(&relation.schema),
                quote_literal(&relation.name)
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
        // A primary key does not have to be unique here, so there is none that names one row.
        Ok(Table { relation, columns, key: Vec::new() })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let limit = page_rows();
        let skipped = if let Position::Offset(skipped) = position { *skipped } else { 0 };
        let sorting_key =
            if selection.sort.is_none() { self.sorting_key(&table.relation).await? } else { String::new() };
        let statement = page_statement(table, selection, &sorting_key, skipped, limit);
        let settings: &[_] = if selection.sort.is_none() { &[STABLE_ORDER] } else { &[] };
        let rows = self.query(&statement, settings, limit).await?.rows;
        let next = (rows.len() == limit).then(|| Position::Offset(skipped + rows.len()));
        Ok(Page { rows, next })
    }

    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        self.query(statement, &[], max_rows).await
    }

    pub(in crate::db) async fn run_and_change(&self, statement: &str, max_rows: usize) -> Result<Changed> {
        self.send(statement, &[], max_rows).await
    }

    pub async fn cancel(&self) -> Result<()> {
        // Stopping a query counts as a write, so this one request goes without the settings.
        let statement =
            format!("KILL QUERY WHERE startsWith(query_id, {})", quote_literal(&self.query_id_prefix));
        let request = self.request(&statement, &[]);
        accepted(request.send().await.map_err(describe)?).await?;
        Ok(())
    }

    /// The expressions the rows are stored in order of, empty when there are none.
    async fn sorting_key(&self, relation: &Relation) -> Result<String> {
        let rows = self
            .rows(&format!(
                "SELECT sorting_key FROM system.tables WHERE database = {} AND name = {}",
                quote_literal(&relation.schema),
                quote_literal(&relation.name)
            ))
            .await?;
        rows.first().map(|row| text(row, 0)).transpose().map(Option::unwrap_or_default)
    }

    async fn rows(&self, statement: &str) -> Result<Vec<Row>> {
        Ok(self.query(statement, &[], usize::MAX).await?.rows)
    }

    async fn query(
        &self,
        statement: &str,
        settings: &[(&str, &str)],
        max_rows: usize,
    ) -> Result<QueryResult> {
        let time_limit = time_limit_seconds().to_string();
        let settings =
            [&READ_ONLY_SETTINGS[..], &[("max_execution_time", time_limit.as_str())][..], settings].concat();
        Ok(self.send(statement, &settings, max_rows).await?.result)
    }

    async fn send(&self, statement: &str, settings: &[(&str, &str)], max_rows: usize) -> Result<Changed> {
        let number = self.query_count.fetch_add(1, Ordering::Relaxed);
        let query_id = format!("{}{number}", self.query_id_prefix);
        let mut parameters = vec![("default_format", FORMAT), ("query_id", &query_id)];
        if self.accepts_settings {
            parameters.extend(SETTINGS);
            parameters.extend(settings);
        }
        let request = self.request(statement, &parameters);
        let response = accepted(request.send().await.map_err(describe)?).await?;
        let format = response.headers().get("X-ClickHouse-Format");
        if format.is_some_and(|format| format != FORMAT) {
            bail!(said!("Remove the FORMAT clause, Swale reads the answer in its own format"));
        }
        let affected_rows = written_rows(&response);
        Ok(Changed { result: read_answer(response, max_rows).await?, affected_rows })
    }

    fn request(&self, statement: &str, parameters: &[(&str, &str)]) -> RequestBuilder {
        let mut url = self.endpoint.url.clone();
        url.query_pairs_mut().extend_pairs(parameters);
        if let Some(database) = &self.endpoint.database {
            url.query_pairs_mut().append_pair("database", database);
        }
        self.client
            .post(url)
            .basic_auth(&self.endpoint.user, self.endpoint.password.as_ref())
            .body(statement.to_owned())
    }
}

/// None when nothing was inserted.
fn written_rows(response: &Response) -> Option<u64> {
    let summary = response.headers().get("X-ClickHouse-Summary")?.to_str().ok()?;
    let summary: Value = serde_json::from_str(summary).ok()?;
    summary["written_rows"].as_str()?.parse().ok().filter(|count| *count > 0)
}

fn read_url(url: &str, password: Option<&str>) -> Result<Endpoint> {
    let url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
    let mut is_secure = false;
    for (name, value) in url.query_pairs() {
        match (name.as_ref(), value.as_ref()) {
            ("secure", "true" | "1") => is_secure = true,
            ("secure", "false" | "0") => is_secure = false,
            _ => bail!(said!("Swale does not know the option %{option}", option = format!("{name}={value}"))),
        }
    }
    let (scheme, default_port) = if is_secure {
        ("https", DEFAULT_TLS_PORT)
    } else {
        ("http", super::Engine::ClickHouse.default_port())
    };
    let host = url.host_str().context(said!("The URL has no host"))?;
    let port = url.port().unwrap_or(default_port);
    let named = |encoded: &str| Some(percent_decode(encoded)).filter(|name| !name.is_empty());
    Ok(Endpoint {
        url: Url::parse(&format!("{scheme}://{host}:{port}/"))
            .context(said!("This is not a valid connection URL"))?,
        user: named(url.username()).unwrap_or_else(|| "default".to_owned()),
        password: password.map(str::to_owned).or_else(|| url.password().map(percent_decode)),
        database: named(url.path().trim_matches('/')),
    })
}

fn percent_decode(encoded: &str) -> String {
    // A form value decodes "+" as a space, which a URL does not.
    let form_value = format!("value={}", encoded.replace('+', "%2B").replace('&', "%26"));
    let decoded = url::form_urlencoded::parse(form_value.as_bytes()).next();
    decoded.map(|(_, value)| value.into_owned()).unwrap_or_default()
}

/// Turns an answer that reports an error into that error.
async fn accepted(response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.bytes().await.map_err(describe)?;
    let message = server_error(&body).unwrap_or_else(|| {
        let start: String = String::from_utf8_lossy(&body).chars().take(MAX_CELL_CHARS).collect();
        anyhow!(said!("The server answered %{status}: %{start}", status, start = start.trim()))
    });
    Err(message)
}

/// Reads line by line and stops at `max_rows`. Dropping the response then ends the query on the server.
async fn read_answer(mut response: Response, max_rows: usize) -> Result<QueryResult> {
    let mut result = QueryResult::default();
    let mut names: Option<Row> = None;
    let mut unread = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => unread.extend_from_slice(&chunk),
            Ok(None) => break,
            // A query that fails halfway writes its error where the next row would be, then breaks the answer off.
            Err(error) => return Err(server_error(&unread).unwrap_or_else(|| describe(error))),
        }
        let Some(end) = unread.iter().rposition(|byte| *byte == b'\n') else { continue };
        let mut line_start = 0;
        for line in unread[..end].split(|byte| *byte == b'\n') {
            let has_every_column = |row: &Row| result.columns.is_empty() || row.len() == result.columns.len();
            let Some(row) = read_row(line).filter(has_every_column) else {
                let mut rest = unread.split_off(line_start);
                while let Ok(Some(chunk)) = response.chunk().await {
                    rest.extend_from_slice(&chunk);
                }
                return Err(server_error(&rest)
                    .unwrap_or_else(|| anyhow!(said!("The server sent a row Swale cannot read"))));
            };
            line_start += line.len() + 1;
            if result.columns.is_empty() {
                match names.take() {
                    None => names = Some(row),
                    Some(names) => result.columns = read_header(names, row),
                }
            } else if result.rows.len() < max_rows {
                result.rows.push(row);
            } else {
                result.is_cut = true;
                return Ok(result);
            }
        }
        unread.drain(..=end);
    }
    if unread.is_empty() {
        return Ok(result);
    }
    Err(server_error(&unread).unwrap_or_else(|| anyhow!(said!("The answer of the server ended early"))))
}

/// None when the line is not a row, which is how an error in the middle of an answer shows.
fn read_row(line: &[u8]) -> Option<Row> {
    // A string may hold any bytes, and JSON only text.
    let values: Vec<Value> = serde_json::from_str(&String::from_utf8_lossy(line)).ok()?;
    let cells = values.into_iter().map(|value| match value {
        Value::Null => None,
        Value::String(text) => Some(text),
        other => Some(other.to_string()),
    });
    Some(cells.collect())
}

fn read_header(names: Row, types: Row) -> Vec<Column> {
    let columns = names.into_iter().zip(types).map(|(name, data_type)| {
        let data_type = data_type.unwrap_or_default();
        Column { name: name.unwrap_or_default(), is_numeric: is_numeric(&data_type), data_type }
    });
    columns.collect()
}

/// The message out of `Code: 62. DB::Exception: Syntax error (SYNTAX_ERROR) (version 25.8.1)`.
fn server_error(answer: &[u8]) -> Option<anyhow::Error> {
    let answer = String::from_utf8_lossy(answer);
    let (_, message) = answer.split_once("DB::Exception: ")?;
    let message = message.rsplit_once(" (version ").map_or(message, |(message, _)| message);
    Some(anyhow!("{}", message.trim()))
}

/// The innermost cause, without the URL and its long list of settings.
fn describe(error: reqwest::Error) -> anyhow::Error {
    anyhow!("{}", anyhow::Error::from(error.without_url()).root_cause())
}

fn page_statement(
    table: &Table,
    selection: &Selection,
    sorting_key: &str,
    skipped: usize,
    limit: usize,
) -> String {
    let cells = table.columns.iter().map(|column| {
        let text = format!("toString(t.{})", quote_identifier(&column.name));
        match selection.value_length.max_chars() {
            Some(max_chars) => format!("substringUTF8({text}, 1, {max_chars})"),
            None => text,
        }
    });
    let selected = cells.collect::<Vec<_>>().join(", ");
    let schema = quote_identifier(&table.relation.schema);
    let name = quote_identifier(&table.relation.name);

    let mut statement = format!("SELECT {selected} FROM {schema}.{name} AS t");
    if !selection.filter.trim().is_empty() {
        // The line break ends a comment in the filter before it reaches the parenthesis.
        statement += &format!(" WHERE ({}\n)", selection.filter);
    }
    if let Some(sort) = &selection.sort {
        let direction = if sort.descending { "DESC" } else { "ASC" };
        // Sorting by every selected cell as well keeps rows with the same value in the same order on every page.
        let cell_numbers: Vec<String> = (1..=table.columns.len()).map(|number| number.to_string()).collect();
        let name = quote_identifier(&sort.column);
        statement += &format!(" ORDER BY t.{name} {direction} NULLS LAST, {}", cell_numbers.join(", "));
    } else if !sorting_key.is_empty() {
        statement += &format!(" ORDER BY {sorting_key}");
    }
    statement + &format!(" LIMIT {limit} OFFSET {skipped}")
}

fn quote_identifier(name: &str) -> String {
    format!("`{}`", name.replace('\\', "\\\\").replace('`', "\\`"))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn is_numeric(data_type: &str) -> bool {
    let inner = data_type.trim_start_matches("LowCardinality(").trim_start_matches("Nullable(");
    let is_number =
        ["Int", "UInt", "Float", "BFloat", "Decimal"].iter().any(|prefix| inner.starts_with(prefix));
    is_number && !inner.starts_with("Interval")
}

fn read_relation(row: &Row) -> Result<Relation> {
    let (schema, name) = (text(row, 0)?, text(row, 1)?);
    let kind = match text(row, 2)?.as_str() {
        "View" => RelationKind::View,
        "MaterializedView" => RelationKind::MaterializedView,
        _ => RelationKind::Table,
    };
    let estimated_rows = row.get(3).and_then(Option::as_ref).and_then(|count| count.parse().ok());
    let id = format!("{}.{}", quote_identifier(&schema), quote_identifier(&name));
    Ok(Relation { id, schema, name, kind, estimated_rows })
}

fn read_column(row: &Row) -> Result<Column> {
    let data_type = text(row, 1)?;
    Ok(Column { name: text(row, 0)?, is_numeric: is_numeric(&data_type), data_type })
}

fn text(row: &Row, index: usize) -> Result<String> {
    row.get(index).cloned().flatten().context(said!("The server left out a value it always sends"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_cannot_end_the_name_or_value_early() {
        assert_eq!(quote_identifier(r"a`b\"), r"`a\`b\\`");
        assert_eq!(quote_literal(r"\'; drop"), r"'\\\'; drop'");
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
        let table = Table { relation, columns: vec![], key: vec![] };
        let selection = Selection { filter: "a OR b -- note".into(), ..Selection::default() };
        let statement = page_statement(&table, &selection, "id", 200, 200);
        assert!(
            statement.ends_with("WHERE (a OR b -- note\n) ORDER BY id LIMIT 200 OFFSET 200"),
            "{statement}"
        );
    }

    #[test]
    fn the_url_says_where_and_how_to_connect() {
        let plain = read_url("clickhouse://db.example", None).unwrap();
        assert_eq!((plain.url.as_str(), plain.user.as_str()), ("http://db.example:8123/", "default"));
        let secure = read_url("clickhouse://me%40x:a+%26b@db.example/shop?secure=true", None).unwrap();
        assert_eq!(secure.url.as_str(), "https://db.example:8443/");
        assert_eq!((secure.user.as_str(), secure.password.as_deref()), ("me@x", Some("a+&b")));
        assert_eq!(secure.database.as_deref(), Some("shop"));
        assert!(read_url("clickhouse://db.example?secure=yes", None).is_err());
    }

    #[test]
    fn an_error_is_found_inside_an_answer() {
        let framed =
            b"\r\n__exception__\r\ntag\r\nCode: 395. DB::Exception: Stop (THROWN) (version 25.8)\n9 tag\r\n";
        assert_eq!(server_error(framed).unwrap().to_string(), "Stop (THROWN)");
        assert!(read_row(b"Code: 395. DB::Exception: Stop").is_none());
    }
}
