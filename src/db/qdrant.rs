//! Qdrant over HTTP. Only endpoints that read are called, except to save changes and in `run_and_change`.

mod structure;

use std::{
    cmp::Reverse, collections::BTreeMap, error::Error as _, future::poll_fn, pin::pin, task::Poll,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::{
    Client, Method, RequestBuilder,
    header::{HeaderMap, HeaderValue},
    redirect,
};
use serde_json::{Map, Value, json};
use tokio::sync::Notify;
use url::Url;

use super::{
    Column, Engine, KeyColumn, MAX_CELL_CHARS, Page, Position, QueryResult, Relation, RelationKind, Row,
    Selection, Table, ValueLength,
    document::Node,
    edit::{self, Access, Change, Changed, ColumnRules, EditRules, StoredRow},
};
use crate::settings::page_rows;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// Stops downloads such as a snapshot before they fill the memory.
const MAX_ANSWER_BYTES: usize = 64 * 1024 * 1024;

const MAX_FIELD_COLUMNS: usize = 8;
const SHOWN_NUMBERS: usize = 4;
const READING_POINT_CALLS: [&str; 4] = ["search", "query", "scroll", "count"];

// The data type says what a column shows, because a payload field or a named vector can have any name.
const ID: &str = "point id";
const FIELD: &str = "payload field";
const PAYLOAD: &str = "json";
const DENSE_VECTOR: &str = "vector";
const SPARSE_VECTOR: &str = "sparse vector";
const MULTI_VECTOR: &str = "multivector";
/// Qdrant calls the vector without a name "". No named vector is expected to be called this.
const DEFAULT_VECTOR_COLUMN: &str = "default vector";

pub struct Qdrant {
    client: Client,
    base: Url,
    cancelled: Notify,
}

impl Qdrant {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
        let mut headers = HeaderMap::new();
        if let Some(api_key) = password.or(url.password()).filter(|key| !key.is_empty()) {
            let mut api_key =
                HeaderValue::from_str(api_key).context(said!("The API key has characters it cannot have"))?;
            api_key.set_sensitive(true);
            headers.insert("api-key", api_key);
        }
        let client = Client::builder()
            .default_headers(headers)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(ANSWER_TIMEOUT)
            // A redirect would carry the API key to another host.
            .redirect(redirect::Policy::none())
            .build()
            .map_err(describe)?;
        let server = Self { client, base: base_url(&url)?, cancelled: Notify::new() };
        server.collection_names().await?;
        Ok(server)
    }

    /// Every request stands on its own, so there is nothing to reconnect.
    pub fn is_closed(&self) -> bool {
        false
    }

    pub async fn current_database(&self) -> Result<String> {
        Ok(String::new())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// shortcut: asks for one collection after the other, upgrade when a server has hundreds of them.
    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let mut relations = Vec::new();
        for name in self.collection_names().await? {
            // A collection dropped meanwhile, or one the key may not open, is still worth listing.
            let count =
                self.collection(&name).await.ok().and_then(|details| details["points_count"].as_u64());
            relations.push(Relation {
                id: name.clone(),
                schema: String::new(),
                name,
                kind: RelationKind::Collection,
                estimated_rows: count,
            });
        }
        Ok(relations)
    }

    /// Payloads have no schema, so the first page decides which fields get a column.
    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let details = self.collection(&relation.name).await?;
        let first_page = json!({"limit": page_rows(), "with_payload": true, "with_vector": false});
        let first_page = self.points(&relation.name, "scroll", &first_page).await?;

        let mut columns = vec![column("id", ID)];
        columns.extend(common_fields(&points_of(first_page)));
        columns.push(column("payload", PAYLOAD));
        columns.extend(vector_columns(&details["config"]["params"]));
        let key = vec![KeyColumn { name: "id".into(), data_type: ID.into() }];
        Ok(Table { relation, columns, key })
    }

    /// shortcut: the server cannot shorten vectors, so whole ones are downloaded and then cut, upgrade by loading
    /// them on demand when pages of long vectors get slow.
    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let length = selection.value_length;
        let vectors = downloaded_vectors(&table.columns, length);
        let mut request = json!({"limit": page_rows(), "with_payload": true, "with_vector": vectors});
        if !selection.filter.trim().is_empty() {
            request["filter"] = parse_filter(&selection.filter)?;
        }
        match position {
            Position::Start => {}
            Position::Cursor(next) => request["offset"] = point_id(next),
            _ => bail!(said!("Qdrant pages start from a point")),
        }
        let answer = self.until_cancelled(self.points(&table.relation.name, "scroll", &request)).await?;
        let next = cell_text(&answer["next_page_offset"]).map(Position::Cursor);
        let rows = points_of(answer).iter().map(|point| read_row(&table.columns, point, length)).collect();
        Ok(Page { rows, next })
    }

    /// Accepts `GET <path>` and `POST /collections/<name>/points/<search, query, scroll or count>` with a JSON body.
    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        let request = match parse_request(&self.base, statement)? {
            Request::Get(url) => self.client.get(url),
            Request::Post(url, body) => self.client.post(url).json(&body),
        };
        Ok(answer_rows(self.until_cancelled(self.send(request)).await?, max_rows))
    }

    /// Accepts any method and path, with a JSON body when there is one.
    pub(in crate::db) async fn run_and_change(&self, statement: &str, max_rows: usize) -> Result<Changed> {
        let (method, url, body) = split_request(&self.base, statement)?;
        let method = Method::from_bytes(method.as_bytes())
            .context(said!("Start with GET, POST, PUT, PATCH or DELETE"))?;
        let mut request = self.client.request(method, url);
        if !body.trim().is_empty() {
            let body: Value = serde_json::from_str(body).context(said!("The body is not valid JSON"))?;
            request = request.json(&body);
        }
        let result = answer_rows(self.until_cancelled(self.send(request)).await?, max_rows);
        Ok(Changed { result, affected_rows: None })
    }

    pub async fn access(&self, table: &Table) -> Result<Access> {
        let locked = |reason: &str| ColumnRules { locked: Some(reason.into()), ..ColumnRules::default() };
        let rules = table.columns.iter().map(|column| match column.data_type.as_str() {
            PAYLOAD => ColumnRules { is_preview: true, ..ColumnRules::default() },
            FIELD => locked(&tr!("Edit this field in the payload column.")),
            ID => locked(&tr!("The id of a point never changes.")),
            _ => locked(&tr!("Vectors are written by the program that makes them.")),
        });
        Ok(Access::Editable(EditRules { columns: rules.collect(), can_add_rows: false }))
    }

    /// The payload as readable JSON.
    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        if table.columns[column].data_type != PAYLOAD {
            bail!(said!("Only the payload can be edited here"));
        }
        let points = self.points_by_id(table, std::slice::from_ref(&key), &[]).await?;
        let point = points.first().context(said!("This point no longer exists"))?;
        let payload = match &point["payload"] {
            Value::Null => "{}".to_owned(),
            payload => serde_json::to_string_pretty(payload)?,
        };
        edit::refuse_too_long(Some(&payload))?;
        Ok(Some(payload))
    }

    /// Sends every change in one request.
    ///
    /// shortcut: Qdrant has no transactions, so a change by someone else in the moment between comparing and saving
    /// is overwritten. Upgrade when Qdrant can make a change depend on the old payload.
    pub(in crate::db) async fn save(&self, table: &Table, changes: &[Change]) -> Result<Vec<Option<Row>>> {
        let vectors = downloaded_vectors(&table.columns, ValueLength::Preview);
        let rows: Vec<&StoredRow> = changes.iter().map(changed_point).collect::<Result<_>>()?;
        let keys: Vec<&[String]> = rows.iter().map(|row| row.key.as_slice()).collect();
        let operations: Vec<Value> =
            changes.iter().map(|change| operation(table, change)).collect::<Result<_>>()?;

        let before = self.points_by_id(table, &keys, &[]).await?;
        for (change, row) in changes.iter().zip(&rows) {
            refuse_changed_point(table, change, row, find_point(&before, &row.key))?;
        }
        let mut address = self.address(&["collections", &table.relation.name, "points", "batch"])?;
        address.set_query(Some("wait=true"));
        self.send(self.client.post(address).json(&json!({ "operations": operations }))).await?;

        let after = self.points_by_id(table, &keys, &vectors).await?;
        let stored = changes.iter().zip(&rows).map(|(change, row)| match change {
            Change::Update { .. } => find_point(&after, &row.key)
                .map(|point| read_row(&table.columns, point, ValueLength::Preview)),
            _ => None,
        });
        Ok(stored.collect())
    }

    async fn points_by_id(&self, table: &Table, keys: &[&[String]], vectors: &[&str]) -> Result<Vec<Value>> {
        let ids: Vec<Value> = keys.iter().filter_map(|key| key.first()).map(|id| point_id(id)).collect();
        let request = json!({ "ids": ids, "with_payload": true, "with_vector": vectors });
        let address = self.address(&["collections", &table.relation.name, "points"])?;
        let mut answer = self.send(self.client.post(address).json(&request)).await?;
        match answer["result"].take() {
            Value::Array(points) => Ok(points),
            _ => bail!(said!("The server did not return the points")),
        }
    }

    /// Hangs up on the running requests. The server may still finish what it started.
    pub async fn cancel(&self) -> Result<()> {
        self.cancelled.notify_waiters();
        Ok(())
    }

    /// The points closest to a stored one, best first and without the point itself, as rows of `columns`.
    pub(super) async fn nearest(
        &self,
        collection: &str,
        id: &str,
        vector: &Column,
        columns: &[Column],
        max_rows: usize,
    ) -> Result<Vec<(Option<String>, Row)>> {
        let request = json!({
            "query": point_id(id),
            "using": vector_name(vector),
            "limit": max_rows,
            "with_payload": true,
            "with_vector": false,
        });
        let answer = self.until_cancelled(self.points(collection, "query", &request)).await?;
        let rows = points_of(answer);
        Ok(rows
            .iter()
            .map(|point| (cell_text(&point["score"]), read_row(columns, point, ValueLength::Preview)))
            .collect())
    }

    /// The payload and each vector with its size and first numbers.
    pub async fn point_tree(&self, table: &Table, key: &[String]) -> Result<Node> {
        let vectors = downloaded_vectors(&table.columns, ValueLength::Preview);
        let mut points = self.points_by_id(table, &[key], &vectors).await?;
        let point = points.first_mut().context(said!("This point no longer exists"))?;
        let row = read_row(&table.columns, point, ValueLength::Preview);
        let vectors = table.columns.iter().zip(row).filter(|(column, _)| is_vector(column));
        let mut fields: Vec<(String, Node)> = vectors
            .filter_map(|(column, text)| Some((column.name.clone(), Node::value("vector", text?))))
            .collect();
        let payload = match point["payload"].take() {
            Value::Null => json!({}),
            payload => payload,
        };
        fields.insert(0, ("payload".to_owned(), Node::of_json(payload)));
        Ok(Node::Fields(fields))
    }

    async fn until_cancelled<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let mut work = pin!(work);
        let mut cancelled = pin!(self.cancelled.notified());
        poll_fn(|context| {
            if cancelled.as_mut().poll(context).is_ready() {
                return Poll::Ready(Err(anyhow!(said!("Cancelled"))));
            }
            work.as_mut().poll(context)
        })
        .await
    }

    async fn collection_names(&self) -> Result<Vec<String>> {
        let answer = self.send(self.client.get(self.address(&["collections"])?)).await?;
        let collections =
            answer["result"]["collections"].as_array().context(said!("This is not a Qdrant server"))?;
        let mut names: Vec<String> = collections.iter().filter_map(|item| cell_text(&item["name"])).collect();
        names.sort();
        Ok(names)
    }

    async fn collection(&self, name: &str) -> Result<Value> {
        let mut answer = self.send(self.client.get(self.address(&["collections", name])?)).await?;
        Ok(answer["result"].take())
    }

    async fn points(&self, collection: &str, call: &str, request: &Value) -> Result<Value> {
        let address = self.address(&["collections", collection, "points", call])?;
        let mut answer = self.send(self.client.post(address).json(request)).await?;
        Ok(answer["result"].take())
    }

    fn address(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| anyhow!(said!("This URL cannot have a path")))?
            .clear()
            .extend(segments);
        Ok(url)
    }

    async fn send(&self, request: RequestBuilder) -> Result<Value> {
        let mut response = request.send().await.map_err(describe)?;
        let status = response.status();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(describe)? {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                bail!(said!(
                    "The answer is larger than %{size} MB. Ask for less",
                    size = MAX_ANSWER_BYTES / 1024 / 1024
                ));
            }
            body.extend_from_slice(&chunk);
        }
        // Some endpoints and refusals answer in plain text.
        let answer = serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
        if status.is_success() {
            return Ok(answer);
        }
        match cell_text(&answer["status"]["error"]).or(cell_text(&answer)).filter(|text| !text.is_empty()) {
            Some(reason) => bail!("{reason}"),
            None => bail!(said!("The server answered %{status}", status)),
        }
    }
}

fn base_url(url: &Url) -> Result<Url> {
    let is_secure = url.query_pairs().any(|(name, value)| name == "secure" && value == "true");
    let scheme = if is_secure { "https" } else { "http" };
    let host = url.host_str().context(said!("The URL has no host"))?;
    let port = url.port().unwrap_or(Engine::Qdrant.default_port());
    Url::parse(&format!("{scheme}://{host}:{port}")).context(said!("This is not a valid connection URL"))
}

fn column(name: &str, data_type: &str) -> Column {
    Column { name: name.into(), data_type: data_type.into(), is_numeric: false }
}

/// The fields that most points have, the most common one first.
fn common_fields(points: &[Value]) -> Vec<Column> {
    #[derive(Default)]
    struct Uses {
        count: usize,
        numbers: usize,
    }
    let mut fields: BTreeMap<&str, Uses> = BTreeMap::new();
    let payloads = points.iter().filter_map(|point| point["payload"].as_object());
    for (name, value) in payloads.flatten().filter(|(_, value)| !value.is_null()) {
        let uses = fields.entry(name).or_default();
        uses.count += 1;
        uses.numbers += usize::from(value.is_number());
    }
    let mut fields: Vec<_> = fields.into_iter().collect();
    fields.sort_by_key(|(_, uses)| Reverse(uses.count));
    fields.truncate(MAX_FIELD_COLUMNS);
    let columns = fields
        .into_iter()
        .map(|(name, uses)| Column { is_numeric: uses.numbers == uses.count, ..column(name, FIELD) });
    columns.collect()
}

/// One column per vector that the collection's settings name.
fn vector_columns(settings: &Value) -> Vec<Column> {
    let dense = &settings["vectors"];
    let is_unnamed = dense["size"].is_number();
    let unnamed = is_unnamed.then(|| dense_column("", dense));
    let named = dense.as_object().filter(|_| !is_unnamed).into_iter().flatten();
    let named = named.map(|(name, settings)| dense_column(name, settings));
    let sparse = settings["sparse_vectors"].as_object().into_iter().flatten();
    let sparse = sparse.map(|(name, _)| column(name, SPARSE_VECTOR));
    unnamed.into_iter().chain(named).chain(sparse).collect()
}

fn dense_column(name: &str, settings: &Value) -> Column {
    let kind = if settings["multivector_config"].is_object() { MULTI_VECTOR } else { DENSE_VECTOR };
    let shown_name = if name.is_empty() { DEFAULT_VECTOR_COLUMN } else { name };
    column(shown_name, &format!("{kind}({})", settings["size"]))
}

/// What Qdrant calls the vector in this column.
fn vector_name(column: &Column) -> &str {
    if column.name == DEFAULT_VECTOR_COLUMN { "" } else { &column.name }
}

/// Whether "similar to this" can search by this column.
pub(super) fn is_vector(column: &Column) -> bool {
    [DENSE_VECTOR, SPARSE_VECTOR, MULTI_VECTOR].iter().any(|kind| column.data_type.starts_with(kind))
}

fn downloaded_vectors(columns: &[Column], length: ValueLength) -> Vec<&str> {
    let is_wanted = |column: &&Column| match length {
        ValueLength::Preview => is_downloaded(column),
        ValueLength::Whole => is_vector(column),
    };
    columns.iter().filter(is_wanted).map(vector_name).collect()
}

fn changed_point(change: &Change) -> Result<&StoredRow> {
    match change {
        Change::Update { row, .. } | Change::Delete { row } => Ok(row),
        Change::Insert { .. } => bail!(said!("A new point needs its vectors, so it cannot be added here")),
    }
}

fn find_point<'a>(points: &'a [Value], key: &[String]) -> Option<&'a Value> {
    points.iter().find(|point| cell_text(&point["id"]).as_ref() == key.first())
}

/// One part of a batch request.
fn operation(table: &Table, change: &Change) -> Result<Value> {
    let id = point_id(changed_point(change)?.key.first().context(said!("The row has no id"))?);
    let Change::Update { cells, .. } = change else { return Ok(json!({ "delete": { "points": [id] } })) };
    match cells.as_slice() {
        [cell] if table.columns[cell.column].data_type == PAYLOAD => {
            let payload = parse_payload(cell.value.as_deref().unwrap_or("{}"))?;
            Ok(json!({ "overwrite_payload": { "payload": payload, "points": [id] } }))
        }
        _ => bail!(said!("Only the payload can be edited here")),
    }
}

fn parse_payload(text: &str) -> Result<Value> {
    let payload: Map<String, Value> = serde_json::from_str(text)
        .context(said!("The payload is not a JSON object like {\"city\": \"Berlin\"}"))?;
    Ok(Value::Object(payload))
}

pub fn statements(table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    let operations = changes.iter().map(|change| Ok(format!("  {}", operation(table, change)?)));
    let operations = operations.collect::<Result<Vec<_>>>()?.join(",\n");
    Ok(vec![format!(
        "POST /collections/{}/points/batch?wait=true\n{{\"operations\": [\n{operations}\n]}}",
        table.relation.name
    )])
}

fn refuse_changed_point(table: &Table, change: &Change, row: &StoredRow, now: Option<&Value>) -> Result<()> {
    let name = edit::name_of(table, change);
    let Some(now) = now else {
        bail!(said!("%{name} no longer exists on the server, so nothing was saved", name))
    };
    let is_same = match change {
        Change::Update { cells, .. } => {
            let original = cells.first().and_then(|cell| cell.original.as_deref()).unwrap_or("{}");
            let now = if now["payload"].is_null() { &json!({}) } else { &now["payload"] };
            parse_payload(original)? == *now
        }
        _ => {
            let now = read_row(&table.columns, now, ValueLength::Preview);
            let payload = table.columns.iter().position(|column| column.data_type == PAYLOAD);
            payload.is_none_or(|payload| now[payload] == row.cells[payload])
        }
    };
    if !is_same {
        bail!(said!(
            "The payload of %{name} was changed on the server meanwhile, so nothing was saved",
            name
        ));
    }
    Ok(())
}

/// A multivector can hold thousands of vectors per point, too many for a page.
fn is_downloaded(column: &Column) -> bool {
    is_vector(column) && !column.data_type.starts_with(MULTI_VECTOR)
}

fn read_row(columns: &[Column], point: &Value, length: ValueLength) -> Row {
    let is_whole = length == ValueLength::Whole;
    let cells = columns.iter().map(|column| match column.data_type.as_str() {
        ID => cell_text(&point["id"]),
        FIELD => cell_text(&point["payload"][&column.name]),
        PAYLOAD => cell_text(&point["payload"]),
        _ if is_whole => find_vector(point, vector_name(column)).and_then(cell_text),
        _ if is_downloaded(column) => vector_text(point, vector_name(column)),
        _ => Some("not loaded".into()),
    });
    if is_whole {
        return cells.collect();
    }
    cells.map(|text| text.map(|text| text.chars().take(MAX_CELL_CHARS + 1).collect())).collect()
}

/// None when the point does not have this vector.
fn find_vector<'a>(point: &'a Value, name: &str) -> Option<&'a Value> {
    // A point that only has the unnamed vector gives it without a name.
    match &point["vector"] {
        Value::Array(_) if name.is_empty() => Some(&point["vector"]),
        vectors => vectors.get(name),
    }
}

/// The first numbers of a vector and how many there are.
fn vector_text(point: &Value, name: &str) -> Option<String> {
    let vector = find_vector(point, name)?;
    if let Some(numbers) = vector.as_array() {
        return Some(shorten(numbers.iter().map(Value::to_string), numbers.len()));
    }
    let (indices, values) = (vector["indices"].as_array()?, vector["values"].as_array()?);
    Some(shorten(indices.iter().zip(values).map(|(index, value)| format!("{index}: {value}")), values.len()))
}

fn shorten(numbers: impl Iterator<Item = String>, count: usize) -> String {
    let shown = numbers.take(SHOWN_NUMBERS).collect::<Vec<_>>().join(", ");
    if count > SHOWN_NUMBERS { format!("[{shown}, …] {count} numbers") } else { format!("[{shown}]") }
}

fn cell_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// Ids are whole numbers or UUIDs, and the two never look alike.
fn point_id(text: &str) -> Value {
    text.parse::<u64>().map_or_else(|_| text.into(), Value::from)
}

fn points_of(mut answer: Value) -> Vec<Value> {
    match answer["points"].take() {
        Value::Array(points) => points,
        _ => Vec::new(),
    }
}

/// Qdrant checks the conditions. An empty filter or a list would be read as something else than was meant.
fn parse_filter(text: &str) -> Result<Value> {
    let filter: Map<String, Value> = serde_json::from_str(text).with_context(|| {
        tr!(
            "The filter is not a JSON object like %{filter_example}",
            filter_example = Engine::Qdrant.filter_example()
        )
    })?;
    Ok(Value::Object(filter))
}

enum Request {
    Get(Url),
    Post(Url, Value),
}

/// The method in capitals, the address and the body.
fn split_request<'a>(base: &Url, statement: &'a str) -> Result<(String, Url, &'a str)> {
    let (method, rest) = statement.trim().split_once(char::is_whitespace).unwrap_or((statement.trim(), ""));
    let rest = rest.trim_start();
    let (address, body) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let (path, query) = address.split_once('?').map_or((address, None), |(path, query)| (path, Some(query)));
    // Only the path of the server's own address changes, so the API key cannot reach another host.
    let mut url = base.clone();
    url.set_path(path);
    url.set_query(query);
    if path.is_empty() {
        bail!(said!("Type GET <path>, or POST /collections/<name>/points/query and a JSON body"));
    }
    Ok((method.to_ascii_uppercase(), url, body))
}

fn parse_request(base: &Url, statement: &str) -> Result<Request> {
    let (method, url, body) = split_request(base, statement)?;
    match method.as_str() {
        "GET" if body.trim().is_empty() => Ok(Request::Get(url)),
        "POST" => {
            let segments: Vec<&str> = url.path_segments().into_iter().flatten().collect();
            if !matches!(segments[..], ["collections", _, "points", call] if READING_POINT_CALLS.contains(&call))
            {
                bail!(said!(
                    "Only POST /collections/<name>/points/{search, query, scroll or count} reads. This may change data"
                ));
            }
            Ok(Request::Post(url, serde_json::from_str(body).context(said!("The body is not valid JSON"))?))
        }
        "PUT" | "PATCH" | "DELETE" => bail!(said!("%{method} changes data", method)),
        _ => bail!(said!("Type GET <path>, or POST /collections/<name>/points/query and a JSON body")),
    }
}

/// A list becomes one row per item and anything else a single row.
fn answer_rows(mut answer: Value, max_rows: usize) -> QueryResult {
    let result = match answer.get_mut("result") {
        Some(result) => result.take(),
        None => answer,
    };
    let items = match result {
        Value::Array(items) => items,
        Value::Object(mut fields) => {
            let list = ["points", "collections", "aliases"].iter().find_map(|name| fields.remove(*name));
            match list {
                Some(Value::Array(items)) => items,
                _ => vec![Value::Object(fields)],
            }
        }
        single => vec![single],
    };

    let mut names: Vec<&str> = Vec::new();
    for (name, _) in items.iter().filter_map(Value::as_object).flatten().filter(|(_, value)| !value.is_null())
    {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    let shown = items.iter().take(max_rows);
    let is_cut = items.len() > max_rows;
    if names.is_empty() {
        let rows = shown.map(|item| vec![cell_text(item)]).collect();
        return QueryResult { columns: vec![column("value", "")], rows, is_cut };
    }
    let rows = shown.map(|item| names.iter().map(|name| cell_text(&item[*name])).collect()).collect();
    QueryResult { columns: names.iter().map(|name| column(name, "")).collect(), rows, is_cut }
}

/// The innermost cause says most. The address is left out because it repeats what the person typed.
fn describe(error: reqwest::Error) -> anyhow::Error {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut cause = error.source();
    while let Some(inner) = cause {
        message = inner.to_string();
        cause = inner.source();
    }
    anyhow!("{message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_requests_only_read_and_stay_on_the_server() {
        let base = base_url(&Url::parse("qdrant://db.example?secure=true").unwrap()).unwrap();
        assert_eq!(base.as_str(), "https://db.example:6333/");
        for path in ["//evil.example/x", "@evil.example/x", "https://evil.example/", "/collections?x=1"] {
            let Request::Get(url) = parse_request(&base, &format!("GET {path}")).unwrap() else {
                panic!("{path}")
            };
            assert_eq!((url.host_str(), url.username()), (Some("db.example"), ""), "{path}");
        }
        assert!(parse_request(&base, "post /collections/a/points/query\n{\"limit\": 1}").is_ok());
        for refused in [
            "DELETE /collections/a",
            "PUT /collections/a {}",
            "POST /collections/a/points/delete {}",
            "POST /collections/a/points {}",
            "POST /collections/a/points/x/../delete {}",
            "POST /collections/a/points/count/../../../b {}",
            "POST /collections/a/points/count",
            "GET /collections {}",
            "",
        ] {
            assert!(parse_request(&base, refused).is_err(), "{refused}");
        }
    }
}
