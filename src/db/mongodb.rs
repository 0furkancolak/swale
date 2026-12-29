//! MongoDB. A document is a row, and its top level fields are the columns.

mod rows;
mod structure;

pub use rows::statements;

use std::{
    hash::{BuildHasher as _, Hasher as _, RandomState},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use bson::{Bson, Document, doc, spec::BinarySubtype};
use mongodb::{
    Client,
    error::{Error, ErrorKind},
    options::ClientOptions,
    results::CollectionType,
};
use url::Url;

use super::{
    Column, Engine, KeyColumn, Page, Position, QueryResult, Relation, RelationKind, Row, Selection, Table,
    document::Node,
};
use crate::settings::{page_rows, time_limit_seconds};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// What a shell opens when nobody names a database.
const DEFAULT_DATABASE: &str = "test";
const SYSTEM_DATABASES: [&str; 3] = ["admin", "config", "local"];

const ID: &str = "_id";
/// Holds what a document has besides the columns, which come from the first documents only.
const OTHER_FIELDS: &str = "(other fields)";
/// Some collections use values as field names, and every document brings new ones.
const MAX_COLUMNS: usize = 100;

const NUMERIC_TYPES: [&str; 4] = ["int", "long", "double", "decimal"];

/// The server has no session that only reads, so only these commands go out.
const READ_COMMANDS: [&str; 13] = [
    "find",
    "aggregate",
    "count",
    "distinct",
    "explain",
    "listCollections",
    "listIndexes",
    "collStats",
    "dbStats",
    "serverStatus",
    "connectionStatus",
    "buildInfo",
    "ping",
];
/// The commands among them that answer with documents instead of one result.
const CURSOR_COMMANDS: [&str; 4] = ["find", "aggregate", "listCollections", "listIndexes"];
/// The stages that let an aggregation write.
const WRITING_STAGES: [&str; 2] = ["$out", "$merge"];

pub struct MongoDb {
    client: Client,
    database: String,
    /// Sent with every command, so `cancel` finds them.
    comment: String,
}

impl MongoDb {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let mut options = client_options(url, password).await?;
        let named_database = options.default_database.take();
        let client = Client::with_options(options).map_err(describe)?;
        let comment = format!("swale-{:016x}", RandomState::new().build_hasher().finish());
        let mut server = Self { client, database: DEFAULT_DATABASE.to_owned(), comment };
        // Also shows whether the server can be reached.
        let databases = server.databases().await?;
        if let Some(database) = named_database.or_else(|| databases.into_iter().next()) {
            server.database = database;
        }
        Ok(server)
    }

    /// The client connects again by itself.
    pub fn is_closed(&self) -> bool {
        false
    }

    pub async fn current_database(&self) -> Result<String> {
        Ok(self.database.clone())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        let mut names = self.client.list_database_names().await.map_err(describe)?;
        names.retain(|name| !SYSTEM_DATABASES.contains(&name.as_str()));
        names.sort();
        Ok(names)
    }

    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let mut collections =
            self.client.database(&self.database).list_collections().await.map_err(describe)?;
        let mut relations = Vec::new();
        while collections.advance().await.map_err(describe)? {
            let collection = collections.deserialize_current().map_err(describe)?;
            if collection.name.starts_with("system.") {
                continue;
            }
            let is_view = matches!(collection.collection_type, CollectionType::View);
            relations.push(Relation {
                id: collection.name.clone(),
                schema: String::new(),
                name: collection.name,
                kind: if is_view { RelationKind::View } else { RelationKind::Collection },
                estimated_rows: None,
            });
        }
        relations.sort_by(|one, next| one.name.cmp(&next.name));
        Ok(relations)
    }

    /// Such as "8.0.4", and the bytes of the database on disk with its indexes.
    pub async fn version_and_bytes(&self) -> Result<(Option<String>, Option<u64>)> {
        let database = self.client.database(&self.database);
        let about = database.run_command(doc! { "buildInfo": 1 }).await.map_err(describe)?;
        let sizes = database.run_command(doc! { "dbStats": 1 }).await.map_err(describe)?;
        Ok((about.get_str("version").ok().map(str::to_owned), whole_number(&sizes, "totalSize")))
    }

    /// The documents of each collection and its bytes on disk, from the server's own statistics.
    pub async fn collection_sizes(&self) -> Result<Vec<(Relation, Option<u64>, Option<u64>)>> {
        let database = self.client.database(&self.database);
        let mut sizes = Vec::new();
        for relation in self.relations().await? {
            if relation.kind != RelationKind::Collection {
                continue;
            }
            let statistics = [doc! { "$collStats": { "storageStats": {} } }];
            let collection = database.collection::<Document>(&relation.name);
            let mut answer = collection.aggregate(statistics).await.map_err(describe)?;
            if answer.advance().await.map_err(describe)? {
                let answer = answer.deserialize_current().map_err(describe)?;
                let statistics = answer.get_document("storageStats")?;
                let (count, bytes) =
                    (whole_number(statistics, "count"), whole_number(statistics, "totalSize"));
                sizes.push((relation, count, bytes));
            }
        }
        Ok(sizes)
    }

    pub async fn open_table(&self, mut relation: Relation) -> Result<Table> {
        let database = self.client.database(&self.database);
        let mut found =
            database.list_collections().filter(doc! { "name": &relation.name }).await.map_err(describe)?;
        if !found.advance().await.map_err(describe)? {
            bail!(said!("%{relation} no longer exists", relation = relation.name));
        }
        // Views may leave the id out, and measurements in a time series are not sorted by it.
        let has_id_order = matches!(
            found.deserialize_current().map_err(describe)?.collection_type,
            CollectionType::Collection
        );
        if has_id_order {
            let documents = database.collection::<Document>(&relation.name);
            relation.estimated_rows = Some(documents.estimated_document_count().await.map_err(describe)?);
        }

        let sample = page_rows();
        let mut pipeline = vec![
            doc! { "$limit": sample as i32 },
            doc! { "$project": { "fields": { "$map": {
                "input": { "$objectToArray": "$$ROOT" },
                "in": { "name": "$$this.k", "type": { "$type": "$$this.v" } },
            } } } },
        ];
        if has_id_order {
            pipeline.insert(0, doc! { "$sort": { ID: 1 } });
        }
        let mut fields = Fields::default();
        self.read(doc! { "aggregate": &relation.name, "pipeline": pipeline }, |document| {
            for field in document.get_array("fields").into_iter().flatten().filter_map(Bson::as_document) {
                if let (Ok(name), Ok(type_name)) = (field.get_str("name"), field.get_str("type")) {
                    fields.add(name, type_name);
                }
            }
            true
        })
        .await?;

        let key = has_id_order.then(|| KeyColumn { name: ID.to_owned(), data_type: fields.type_of(ID) });
        let mut columns = fields.into_columns();
        let has_shown_all = relation.estimated_rows.is_some_and(|count| count <= sample as u64);
        if !has_shown_all || columns.len() > MAX_COLUMNS {
            columns.truncate(MAX_COLUMNS);
            columns.push(Column { name: OTHER_FIELDS.into(), data_type: "object".into(), is_numeric: false });
        }
        Ok(Table { relation, columns, key: key.into_iter().collect() })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let limit = page_rows();
        let has_id_order = !table.key.is_empty();
        let mut rows = Vec::new();
        let mut last_id = None;
        let max_chars = selection.value_length.max_chars();
        self.read(find_command(table, selection, position, limit)?, |mut document| {
            last_id = document.get(ID).cloned();
            rows.push(read_document(&mut document, &table.columns, max_chars));
            true
        })
        .await?;
        let next = match last_id {
            _ if rows.len() < limit => None,
            Some(id) if has_id_order && selection.sort.is_none() => {
                Some(Position::AfterKey(vec![id.into_canonical_extjson().to_string()]))
            }
            _ => {
                let skipped = if let Position::Offset(skipped) = position { *skipped } else { 0 };
                Some(Position::Offset(skipped + rows.len()))
            }
        };
        Ok(Page { rows, next })
    }

    /// Takes a command as the server documents it, such as `{"find": "users", "limit": 20}`.
    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        let command: Document = serde_json::from_str(statement).context(said!(
            "This is not a JSON command like %{example}",
            example = r#"{"find": "users", "limit": 20}"#
        ))?;
        check_reads_only(&command)?;

        let mut fields = Fields::default();
        let mut documents: Vec<Vec<(usize, Option<String>)>> = Vec::new();
        let mut is_cut = false;
        self.read(command, |document| {
            is_cut = documents.len() == max_rows;
            if !is_cut {
                let cells = document.into_iter().map(|(name, value)| {
                    let index = fields.add(&name, type_name(&value));
                    (index, read_value(value))
                });
                documents.push(cells.collect());
            }
            !is_cut
        })
        .await?;

        let columns = fields.into_columns();
        let rows = documents.into_iter().map(|cells| {
            let mut row: Row = vec![None; columns.len()];
            for (index, value) in cells {
                row[index] = value;
            }
            row
        });
        Ok(QueryResult { rows: rows.collect(), columns, is_cut })
    }

    pub async fn document_tree(&self, table: &Table, key: &[String]) -> Result<Node> {
        let document = self.document(table, key).await?.context(said!("This document no longer exists"))?;
        Ok(node_of(Bson::Document(document)))
    }

    pub async fn cancel(&self) -> Result<()> {
        let admin = self.client.database("admin");
        // An operation that fetches more documents only carries the comment of the command that began it.
        let is_ours = doc! { "$or": [
            { "command.comment": &self.comment },
            { "cursor.originatingCommand.comment": &self.comment },
        ] };
        let mut running = admin
            .aggregate([doc! { "$currentOp": {} }, doc! { "$match": is_ours }])
            .await
            .map_err(describe)?;
        while running.advance().await.map_err(describe)? {
            if let Some(operation) = running.deserialize_current().map_err(describe)?.get("opid") {
                admin.run_command(doc! { "killOp": 1, "op": operation }).await.map_err(describe)?;
            }
        }
        Ok(())
    }

    /// Hands over one document at a time until `take` returns false, so large ones are never held together.
    async fn read(&self, mut command: Document, mut take: impl FnMut(Document) -> bool) -> Result<()> {
        let is_cursor_command =
            command.keys().next().is_some_and(|name| CURSOR_COMMANDS.contains(&name.as_str()));
        if command.contains_key("aggregate") && !command.contains_key("cursor") {
            command.insert("cursor", doc! {});
        }
        command.insert("comment", &self.comment);
        if !command.contains_key("maxTimeMS") {
            command.insert("maxTimeMS", time_limit_seconds() as i64 * 1_000);
        }
        let database = self.client.database(&self.database);
        if !is_cursor_command {
            take(database.run_command(command).await.map_err(describe)?);
            return Ok(());
        }
        let mut documents = database.run_cursor_command(command).await.map_err(describe)?;
        while documents.advance().await.map_err(describe)? {
            if !take(documents.deserialize_current().map_err(describe)?) {
                break;
            }
        }
        Ok(())
    }
}

/// The server chooses the type of a number by its size.
fn whole_number(document: &Document, name: &str) -> Option<u64> {
    match document.get(name)? {
        Bson::Int32(number) => u64::try_from(*number).ok(),
        Bson::Int64(number) => u64::try_from(*number).ok(),
        Bson::Double(number) => Some(*number as u64),
        _ => None,
    }
}

async fn client_options(url: &str, password: Option<&str>) -> Result<ClientOptions> {
    let mut url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
    if password.is_some() && url.set_password(password).is_err() {
        bail!(said!("This is not a valid connection URL"));
    }
    let mut options = ClientOptions::parse(url.as_str()).await.map_err(describe)?;
    options.app_name = Some("Swale".to_owned());
    options.connect_timeout = Some(CONNECT_TIMEOUT);
    options.server_selection_timeout = Some(CONNECT_TIMEOUT);
    // A member of a replica set answers with the names of the others, which only work inside its own network.
    let names_one_server = options.hosts.len() == 1 && url.scheme() == "mongodb";
    let names_a_group = options.repl_set_name.is_some() || options.load_balanced == Some(true);
    if names_one_server && !names_a_group && options.direct_connection.is_none() {
        options.direct_connection = Some(true);
    }
    Ok(options)
}

fn find_command(table: &Table, selection: &Selection, position: &Position, limit: usize) -> Result<Document> {
    let mut filter = Document::new();
    if !selection.filter.trim().is_empty() {
        filter = serde_json::from_str(&selection.filter).with_context(|| {
            tr!(
                "The filter is not a JSON object like %{filter_example}",
                filter_example = Engine::MongoDb.filter_example()
            )
        })?;
    }
    if let Position::AfterKey(last) = position {
        let last: Bson =
            serde_json::from_str(last.first().context(said!("The page has no place to start from"))?)?;
        // A plain "$gt" only finds ids of the same type.
        let after_last = doc! { "$expr": { "$gt": [format!("${ID}"), { "$literal": last }] } };
        filter = doc! { "$and": [filter, after_last] };
    }
    let mut order = Document::new();
    if let Some(sort) = &selection.sort {
        order.insert(&sort.column, if sort.descending { -1 } else { 1 });
    }
    // The id keeps documents with the same value in the same order on every page.
    // shortcut: without it such documents may move between pages, upgrade when sorting views matters.
    if !table.key.is_empty() && !order.contains_key(ID) {
        order.insert(ID, 1);
    }
    let skipped = if let Position::Offset(skipped) = position { *skipped } else { 0 };
    Ok(doc! {
        "find": &table.relation.name,
        "filter": filter,
        "sort": order,
        "skip": skipped as i64,
        "limit": limit as i32,
        "allowDiskUse": true,
    })
}

fn check_reads_only(command: &Document) -> Result<()> {
    let Some((name, value)) = command.iter().next() else { bail!(said!("The command is empty")) };
    if !READ_COMMANDS.contains(&name.as_str()) {
        bail!(said!("Swale only runs commands that read: %{commands}", commands = READ_COMMANDS.join(", ")));
    }
    if let (Bson::Document(explained), "explain") = (value, name.as_str()) {
        check_reads_only(explained)?;
    }
    if let Some(stage) = WRITING_STAGES.into_iter().find(|stage| mentions(command, stage)) {
        bail!(said!("Swale only runs commands that read, and %{stage} writes", stage));
    }
    Ok(())
}

fn mentions(document: &Document, wanted: &str) -> bool {
    fn is_in(value: &Bson, wanted: &str) -> bool {
        match value {
            Bson::Document(document) => mentions(document, wanted),
            Bson::Array(values) => values.iter().any(|value| is_in(value, wanted)),
            _ => false,
        }
    }
    document.iter().any(|(name, value)| name == wanted || is_in(value, wanted))
}

/// The fields seen so far, each with the types it had, in the order they appeared.
#[derive(Default)]
struct Fields {
    list: Vec<(String, Vec<String>)>,
}

impl Fields {
    fn add(&mut self, name: &str, type_name: &str) -> usize {
        let known = self.list.iter().position(|(known, _)| known == name);
        let index = known.unwrap_or_else(|| {
            self.list.push((name.to_owned(), Vec::new()));
            self.list.len() - 1
        });
        let types = &mut self.list[index].1;
        if type_name != "null" && !types.iter().any(|known| known == type_name) {
            types.push(type_name.to_owned());
        }
        index
    }

    fn type_of(&self, name: &str) -> String {
        let field = self.list.iter().find(|(known, _)| known == name);
        field.map(|(_, types)| types.join(" | ")).unwrap_or_default()
    }

    fn into_columns(self) -> Vec<Column> {
        let columns = self.list.into_iter().map(|(name, types)| Column {
            name,
            is_numeric: !types.is_empty() && types.iter().all(|name| NUMERIC_TYPES.contains(&name.as_str())),
            data_type: types.join(" | "),
        });
        columns.collect()
    }
}

/// shortcut: the server sends whole documents and they are cut here, upgrade when pages of large documents are slow.
fn read_document(document: &mut Document, columns: &[Column], max_chars: Option<usize>) -> Row {
    let mut row: Row = Vec::with_capacity(columns.len());
    for column in columns {
        let value = if column.name == OTHER_FIELDS {
            // Every other column came before this one and took its field.
            let rest = std::mem::take(document);
            if rest.is_empty() { Bson::Null } else { Bson::Document(rest) }
        } else {
            document.remove(&column.name).unwrap_or(Bson::Null)
        };
        row.push(read_value(value).map(|text| cut(text, max_chars)));
    }
    row
}

fn cut(text: String, max_chars: Option<usize>) -> String {
    match max_chars.and_then(|limit| text.char_indices().nth(limit)) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn read_value(value: Bson) -> Option<String> {
    Some(match value {
        Bson::Null | Bson::Undefined => return None,
        Bson::String(text) | Bson::Symbol(text) => text,
        Bson::ObjectId(id) => id.to_hex(),
        Bson::Double(number) => format!("{number:?}"),
        Bson::Decimal128(number) => number.to_string(),
        Bson::DateTime(time) => {
            time.try_to_rfc3339_string().unwrap_or_else(|_| time.timestamp_millis().to_string())
        }
        Bson::Binary(binary) => match (binary.subtype, binary.to_uuid()) {
            (BinarySubtype::Uuid, Ok(uuid)) => uuid.to_string(),
            _ => {
                let digits: String = binary.bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                format!("0x{digits}")
            }
        },
        // Int64 as well, which JSON writes like any other number.
        other => other.into_relaxed_extjson().to_string(),
    })
}

/// The names that `$type` uses on the server.
fn type_name(value: &Bson) -> &'static str {
    match value {
        Bson::Null | Bson::Undefined => "null",
        Bson::String(_) => "string",
        Bson::ObjectId(_) => "objectId",
        Bson::Int32(_) => "int",
        Bson::Int64(_) => "long",
        Bson::Double(_) => "double",
        Bson::Decimal128(_) => "decimal",
        Bson::Boolean(_) => "bool",
        Bson::DateTime(_) => "date",
        Bson::Array(_) => "array",
        Bson::Document(_) => "object",
        Bson::Binary(_) => "binData",
        Bson::Timestamp(_) => "timestamp",
        Bson::RegularExpression(_) => "regex",
        _ => "other",
    }
}

fn node_of(value: Bson) -> Node {
    match value {
        Bson::Document(fields) => {
            Node::Fields(fields.into_iter().map(|(name, value)| (name, node_of(value))).collect())
        }
        Bson::Array(items) => Node::List(items.into_iter().map(node_of).collect()),
        value => {
            let kind = type_name(&value);
            Node::value(kind, read_value(value).unwrap_or_else(|| "null".into()))
        }
    }
}

/// Says what the server said, without the labels and codes around it.
fn describe(error: Error) -> anyhow::Error {
    match error.kind.as_ref() {
        ErrorKind::Command(answer) => anyhow!("{}", answer.message),
        ErrorKind::ServerSelection { message, .. } => anyhow!("{}", why_no_server(message)),
        kind => anyhow!("{kind}"),
    }
}

/// The driver answers with everything it knows about all servers. A person needs the first cause in it.
fn why_no_server(message: &str) -> String {
    let cause = message.split_once("Error: Kind: ").map(|(_, rest)| rest);
    let cause = cause
        .and_then(|rest| rest.split(", labels:").next())
        .map(|cause| cause.trim_start_matches("I/O error: "));
    match cause {
        Some(cause) => tr!("No server answered: %{cause}", cause),
        None => tr!("No server answered in time. Is it running, and is the address right?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_server_is_told_without_the_topology() {
        let refused = "Server selection timeout: No available servers. Topology: { Type: Unknown, Servers: [ { Address: \
                       127.0.0.1:1, Type: Unknown, Error: Kind: I/O error: Connection refused (os error 61), labels: {} } ] }";
        assert_eq!(why_no_server(refused), "No server answered: Connection refused (os error 61)");
        assert!(!why_no_server("Server selection timeout: Topology: { Type: Unknown }").contains("Topology"));
    }

    #[test]
    fn typed_commands_only_read() {
        let check = |command: &str| check_reads_only(&serde_json::from_str(command).unwrap());
        check(r#"{"find": "a", "filter": {"insert": 1}}"#).unwrap();
        check(r#"{"explain": {"find": "a"}}"#).unwrap();
        for command in [
            "{}",
            r#"{"insert": "a", "documents": [{}]}"#,
            r#"{"delete": "a", "find": "a"}"#,
            r#"{"explain": {"delete": "a"}}"#,
            r#"{"aggregate": "a", "pipeline": [{"$match": {}}, {"$out": "b"}]}"#,
            r#"{"explain": {"aggregate": "a", "pipeline": [{"$merge": {"into": "b"}}]}}"#,
        ] {
            assert!(check(command).is_err(), "{command}");
        }
    }
}
