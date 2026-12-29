//! What a database holds besides rows: functions, sequences and types, and how each thing is defined.
//!
//! An engine without a file here still shows the columns of a table.

mod cassandra;
mod clickhouse;
mod facts;
mod mysql;
mod postgres;
pub mod references;
mod sqlite;

use anyhow::{Result, bail};

pub use facts::{
    ConnectionUse, Facts, SystemObjects, TableSize, connection_use, has_system_objects, largest_tables,
    read_facts, system_objects,
};

use super::{Engine, Relation, Server, sql::quote_identifier};

/// Things in a schema that hold no rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectKind {
    Function,
    Sequence,
    Type,
}

/// How many objects of one kind a schema has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectCount {
    pub schema: String,
    pub kind: ObjectKind,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    /// Unique among the objects of its kind in the database.
    pub id: String,
    pub schema: String,
    /// With the arguments when functions may share a name.
    pub name: String,
    pub kind: ObjectKind,
}

/// How a table, a view or an object is defined. A list is empty when there is nothing of its kind.
#[derive(Clone, Debug, Default)]
pub struct Structure {
    /// What describes the whole table, such as its size and how it is stored.
    pub facts: Vec<Fact>,
    pub partitions: Vec<Partition>,
    pub columns: Vec<ColumnDetails>,
    pub indexes: Vec<IndexDetails>,
    pub constraints: Vec<Definition>,
    /// Foreign keys of this table.
    pub references: Vec<Definition>,
    /// Foreign keys of other tables that point here, each named after its table.
    pub referenced_by: Vec<Definition>,
    pub triggers: Vec<Definition>,
    /// The statement that creates it. Empty when the engine has none.
    pub statement: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    pub name: String,
    pub value: Quantity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Quantity {
    Text(String),
    Count(u64),
    Bytes(u64),
}

/// A part of a table that the server stores apart from the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub parts: u64,
    pub rows: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnDetails {
    pub name: String,
    pub data_type: String,
    pub is_nullable: bool,
    pub is_in_key: bool,
    /// Also says how a generated column gets its value.
    pub default: String,
    pub comment: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexDetails {
    pub name: String,
    pub definition: String,
    pub bytes: Option<u64>,
    /// How often queries used it since the server started counting. None when the server does not say.
    pub uses: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Definition {
    pub name: String,
    pub text: String,
}

/// Kinds without any object are left out.
pub async fn count_objects(server: &Server) -> Result<Vec<ObjectCount>> {
    match server.engine() {
        Engine::Postgres => postgres::count_objects(server).await,
        Engine::MySql => mysql::count_objects(server).await,
        _ => Ok(Vec::new()),
    }
}

/// In name order.
pub async fn list_objects(server: &Server, schema: &str, kind: ObjectKind) -> Result<Vec<Object>> {
    match server.engine() {
        Engine::Postgres => postgres::list_objects(server, schema, kind).await,
        Engine::MySql => mysql::list_functions(server, schema).await,
        _ => Ok(Vec::new()),
    }
}

/// Whether there is more to say about a table than its rows show.
pub fn has_structure(engine: Engine) -> bool {
    engine != Engine::Redis
}

/// Whether the structure of a table comes with the statement that creates it.
pub fn has_statement(engine: Engine) -> bool {
    engine.speaks_sql()
}

/// The columns that decide where a row is stored. Rows with the same values in them come one after the other. Empty
/// for every engine that does not work this way.
pub async fn partition_key(server: &Server, relation: &Relation) -> Result<Vec<String>> {
    match server.engine() {
        Engine::Cassandra => cassandra::partition_key(server, relation).await,
        _ => Ok(Vec::new()),
    }
}

pub async fn describe_relation(server: &Server, relation: &Relation) -> Result<Structure> {
    match server.engine() {
        Engine::Postgres => postgres::describe_relation(server, relation).await,
        Engine::MySql => mysql::describe_relation(server, relation).await,
        Engine::ClickHouse => clickhouse::describe_relation(server, relation).await,
        Engine::Sqlite => sqlite::describe_relation(server, relation).await,
        Engine::Cassandra => cassandra::describe_relation(server, relation).await,
        _ => match server {
            Server::MongoDb(engine) => engine.structure(relation).await,
            Server::Elasticsearch(engine) => engine.structure(relation).await,
            Server::Qdrant(engine) => {
                let fields = describe_columns(server, relation).await?;
                Ok(Structure { columns: fields.columns, ..engine.structure(relation).await? })
            }
            _ => describe_columns(server, relation).await,
        },
    }
}

pub async fn describe_object(server: &Server, object: &Object) -> Result<Structure> {
    let statement = match server.engine() {
        Engine::Postgres => postgres::object_statement(server, object).await?,
        Engine::MySql => mysql::function_statement(server, object).await?,
        _ => bail!(said!("%{object} cannot be shown", object = object.name)),
    };
    Ok(Structure { statement, ..Structure::default() })
}

/// None for an engine without statements like SQL.
pub fn select_statement(engine: Engine, relation: &Relation) -> Option<String> {
    if !engine.looks_like_sql() {
        return None;
    }
    let quote = match engine {
        Engine::MySql | Engine::ClickHouse => backtick,
        _ => quote_identifier,
    };
    let schema = Some(&relation.schema).filter(|schema| !schema.is_empty());
    let name: Vec<String> = schema.into_iter().chain([&relation.name]).map(|part| quote(part)).collect();
    let name = name.join(".");
    Some(match engine {
        Engine::SqlServer => format!("SELECT TOP 100 * FROM {name};"),
        _ => format!("SELECT * FROM {name} LIMIT 100;"),
    })
}

async fn describe_columns(server: &Server, relation: &Relation) -> Result<Structure> {
    let table = server.open_table(relation.clone()).await?;
    let is_in_key = |name: &str| table.key.iter().any(|column| column.name == name);
    let columns = table.columns.iter().map(|column| ColumnDetails {
        name: column.name.clone(),
        data_type: column.data_type.clone(),
        is_nullable: !is_in_key(&column.name),
        is_in_key: is_in_key(&column.name),
        default: String::new(),
        comment: String::new(),
    });
    Ok(Structure { columns: columns.collect(), ..Structure::default() })
}

/// Runs a query that returns `N` columns. NULL becomes an empty text.
async fn read<const N: usize>(server: &Server, query: &str) -> Result<Vec<[String; N]>> {
    let result = server.run(query, usize::MAX).await?;
    let rows = result.rows.into_iter().map(|row| {
        let texts: Vec<String> = row.into_iter().map(Option::unwrap_or_default).collect();
        match <[String; N]>::try_from(texts) {
            Ok(texts) => Ok(texts),
            Err(texts) => bail!(said!(
                "The server sent %{count} values where %{expected} were expected",
                count = texts.len(),
                expected = N
            )),
        }
    });
    rows.collect()
}

async fn read_definitions(server: &Server, query: &str) -> Result<Vec<Definition>> {
    let rows = read(server, query).await?;
    Ok(rows.into_iter().map(|[name, text]| Definition { name, text }).collect())
}

/// A text value for servers that read backslashes in it.
fn escaped_literal(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn backtick(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}
