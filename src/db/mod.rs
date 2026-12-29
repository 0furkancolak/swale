//! Talks to database servers. Nothing here knows about the window.
//!
//! Every engine has a module with the same functions, and `Server` picks the module. Adding an engine means
//! adding a variant here and nothing in the views.

pub mod cassandra;
pub mod clickhouse;
pub mod cql;
pub mod details;
pub mod document;
pub mod edit;
pub mod elasticsearch;
pub mod http_json;
pub mod mongodb;
pub mod mysql;
pub mod postgres;
pub mod qdrant;
pub mod redis;
pub mod script;
pub mod similar;
pub mod sql;
pub mod sqlite;
pub mod sqlserver;
pub mod words;

use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use url::Url;

use crate::{
    connection_url,
    guard::{self, Approval, Undo},
    secrets::{self, IsTunnelled},
    session_settings::Setting,
    tunnel,
    undo::{
        self, Outlook,
        back::{Preview, Verdict, Way},
        dropped::DropStatement,
    },
};
use document::Node;
use edit::{Access, Change, Changed, SqlSession as _};
use redis::content::KeyContent;

pub const PAGE_ROWS: usize = 200;
/// Longer values are cut on the server where it can do that, so a page never downloads megabytes of JSON. One
/// character more than this arrives when a value was cut.
pub const MAX_CELL_CHARS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Postgres,
    MySql,
    ClickHouse,
    Redis,
    Qdrant,
    Sqlite,
    MongoDb,
    SqlServer,
    /// ScyllaDB too.
    Cassandra,
    /// OpenSearch too.
    Elasticsearch,
}

impl Engine {
    pub const ALL: [Self; 10] = [
        Self::Postgres,
        Self::MySql,
        Self::SqlServer,
        Self::Sqlite,
        Self::MongoDb,
        Self::ClickHouse,
        Self::Redis,
        Self::Cassandra,
        Self::Elasticsearch,
        Self::Qdrant,
    ];

    pub fn of_url(url: &Url) -> Option<Self> {
        match url.scheme() {
            "postgres" | "postgresql" | "pgsql" | "postgis" => Some(Self::Postgres),
            "mysql" | "mysql2" => Some(Self::MySql),
            "clickhouse" => Some(Self::ClickHouse),
            "redis" | "rediss" => Some(Self::Redis),
            "qdrant" => Some(Self::Qdrant),
            "sqlite" => Some(Self::Sqlite),
            "mongodb" | "mongodb+srv" => Some(Self::MongoDb),
            "sqlserver" | "mssql" => Some(Self::SqlServer),
            "cassandra" => Some(Self::Cassandra),
            "elasticsearch" => Some(Self::Elasticsearch),
            _ => None,
        }
    }

    pub const fn scheme(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::MySql => "mysql",
            Self::ClickHouse => "clickhouse",
            Self::Redis => "redis",
            Self::Qdrant => "qdrant",
            Self::Sqlite => "sqlite",
            Self::MongoDb => "mongodb",
            Self::SqlServer => "sqlserver",
            Self::Cassandra => "cassandra",
            Self::Elasticsearch => "elasticsearch",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::MySql => "MySQL",
            Self::ClickHouse => "ClickHouse",
            Self::Redis => "Redis",
            Self::Qdrant => "Qdrant",
            Self::Sqlite => "SQLite",
            Self::MongoDb => "MongoDB",
            Self::SqlServer => "SQL Server",
            Self::Cassandra => "Cassandra",
            Self::Elasticsearch => "Elasticsearch",
        }
    }

    /// Opens a file, and has no server, login or port.
    pub fn is_file(self) -> bool {
        self == Self::Sqlite
    }

    pub const fn default_port(self) -> u16 {
        match self {
            Self::Sqlite => 0,
            Self::MongoDb => 27017,
            Self::SqlServer => 1433,
            Self::Postgres => 5432,
            Self::MySql => 3306,
            Self::ClickHouse => 8123,
            Self::Redis => 6379,
            Self::Qdrant => 6333,
            Self::Cassandra => 9042,
            Self::Elasticsearch => 9200,
        }
    }

    /// Shows how a filter is written for this engine.
    pub fn filter_example(self) -> &'static str {
        match self {
            Self::Postgres | Self::MySql | Self::ClickHouse | Self::Sqlite | Self::SqlServer => {
                "status = 'paid'"
            }
            Self::MongoDb => r#"{"status": "paid"}"#,
            Self::Redis => "user:*",
            Self::Cassandra => "status = 'paid' ALLOW FILTERING",
            Self::Elasticsearch => "status:paid AND total:>100",
            Self::Qdrant => r#"{"must": [{"key": "city", "match": {"value": "Berlin"}}]}"#,
        }
    }

    pub fn speaks_sql(self) -> bool {
        matches!(self, Self::Postgres | Self::MySql | Self::ClickHouse | Self::Sqlite | Self::SqlServer)
    }

    /// Its statements look like SQL in the editor, although not everything SQL has works.
    pub fn looks_like_sql(self) -> bool {
        self.speaks_sql() || self == Self::Cassandra
    }

    pub fn can_sort(self) -> bool {
        self.speaks_sql() || self == Self::MongoDb
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationKind {
    Table,
    View,
    MaterializedView,
    ForeignTable,
    /// A MongoDB or Qdrant collection, or an index of Elasticsearch.
    Collection,
    /// The keys of a Redis database.
    Keys,
}

/// A table or anything else that can be read like one.
#[derive(Clone, Debug)]
pub struct Relation {
    /// Unique within the database, and the same after a reload.
    pub id: String,
    /// Empty for engines without schemas.
    pub schema: String,
    pub name: String,
    pub kind: RelationKind,
    /// From the server's statistics. None when it has none.
    pub estimated_rows: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub is_numeric: bool,
}

#[derive(Clone, Debug)]
pub struct KeyColumn {
    pub name: String,
    pub data_type: String,
}

/// A relation with what is needed to read it page by page.
#[derive(Clone, Debug)]
pub struct Table {
    pub relation: Relation,
    pub columns: Vec<Column>,
    /// The primary key, in key order. Empty when there is none.
    pub key: Vec<KeyColumn>,
}

/// Which rows of a table to read, and in what order.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    /// In the engine's own language, as the person typed it. Empty for every row.
    pub filter: String,
    /// None reads in the order that is cheapest for the server.
    pub sort: Option<Sort>,
    pub value_length: ValueLength,
}

/// How much of a long value to read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueLength {
    /// Cut after `MAX_CELL_CHARS`, for the screen.
    #[default]
    Preview,
    /// Never cut, for exports.
    Whole,
}

impl ValueLength {
    /// None for no limit.
    pub fn max_chars(self) -> Option<usize> {
        match self {
            Self::Preview => Some(MAX_CELL_CHARS + 1),
            Self::Whole => None,
        }
    }

    /// For engines that cannot cut on the server.
    pub fn cut(self, text: String) -> String {
        match self.max_chars() {
            Some(limit) => text.chars().take(limit).collect(),
            None => text,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: String,
    pub descending: bool,
}

/// Where a page starts. Each engine uses the variants that suit it and only sees the ones it returned.
#[derive(Clone, Debug)]
pub enum Position {
    Start,
    AfterKey(Vec<String>),
    /// shortcut: the server rereads every skipped row, upgrade when browsing unkeyed or sorted tables gets slow.
    Offset(usize),
    /// Whatever the server calls the next page.
    Cursor(String),
}

/// One value per column. None is NULL.
pub type Row = Vec<Option<String>>;

#[derive(Debug, Default)]
pub struct Page {
    pub rows: Vec<Row>,
    /// None on the last page.
    pub next: Option<Position>,
}

/// What a typed query or command returned.
#[derive(Debug, Default)]
pub struct QueryResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    /// The server had more rows than were asked for.
    pub is_cut: bool,
}

pub enum Server {
    Postgres(postgres::Postgres),
    MySql(mysql::MySql),
    ClickHouse(clickhouse::ClickHouse),
    Redis(redis::Redis),
    Qdrant(qdrant::Qdrant),
    Sqlite(sqlite::Sqlite),
    MongoDb(mongodb::MongoDb),
    SqlServer(sqlserver::SqlServer),
    Cassandra(cassandra::Cassandra),
    Elasticsearch(elasticsearch::Elasticsearch),
}

impl Drop for Server {
    fn drop(&mut self) {
        tunnel::leave(self);
    }
}

/// Runs the same call on whichever engine is connected.
macro_rules! on_engine {
    ($server:expr, $engine:ident => $call:expr) => {
        match $server {
            Server::Postgres($engine) => $call,
            Server::MySql($engine) => $call,
            Server::ClickHouse($engine) => $call,
            Server::Redis($engine) => $call,
            Server::Qdrant($engine) => $call,
            Server::Sqlite($engine) => $call,
            Server::MongoDb($engine) => $call,
            Server::SqlServer($engine) => $call,
            Server::Cassandra($engine) => $call,
            Server::Elasticsearch($engine) => $call,
        }
    };
}

/// Runs the same call on a connection that may write. Only engines with transactions have one.
macro_rules! on_changing_session {
    ($server:expr, $session:ident => $call:expr) => {
        match $server {
            Server::Postgres(engine) => {
                #[allow(unused_mut, reason = "not every call changes it")]
                let mut $session = engine.changing_session().await?;
                $call
            }
            Server::MySql(engine) => {
                #[allow(unused_mut, reason = "not every call changes it")]
                let mut $session = engine.changing_session().await?;
                $call
            }
            Server::Sqlite(engine) => {
                #[allow(unused_mut, reason = "not every call changes it")]
                let mut $session = engine.changing_session().await?;
                $call
            }
            _ => {
                bail!(said!("Swale cannot undo changes in %{engine} yet", engine = $server.engine().label()))
            }
        }
    };
}

/// What can become of a change, and how when something can.
type LookedBack = (Verdict, Option<(Way, Preview)>);

/// How to reach a server, apart from its URL.
#[derive(Clone, Copy)]
pub struct Opening<'a> {
    pub password: Option<&'a str>,
    pub is_tunnelled: IsTunnelled,
    /// For every session. Only PostgreSQL and MySQL have them.
    pub settings: &'a [Setting],
}

impl Server {
    /// Must run inside a tokio runtime, which then drives the connection until the server is dropped.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let opening = Opening { password, is_tunnelled: IsTunnelled::No, settings: &[] };
        Self::connect_with(url, &opening).await
    }

    /// Through a tunnel the URL is one of `ConnectionUrl::through_local_port`.
    pub async fn connect_with(url: &str, opening: &Opening<'_>) -> Result<Self> {
        // Drivers repeat what they do not understand, and that can be a password in the wrong place.
        let server = Self::connect_to(url, opening).await;
        server.map_err(|error| secrets::hide_in_error(error, url, opening.password))
    }

    async fn connect_to(url: &str, opening: &Opening<'_>) -> Result<Self> {
        let (engine, url, password) = connection_url::for_driver(url, opening.password)?;
        let (url, password) = (url.as_str(), password.as_deref());
        let opening = Opening { password, ..*opening };
        Ok(match engine {
            Engine::Postgres => Self::Postgres(postgres::Postgres::connect_with(url, &opening).await?),
            Engine::MySql => Self::MySql(mysql::MySql::connect_with(url, &opening).await?),
            Engine::ClickHouse => Self::ClickHouse(clickhouse::ClickHouse::connect(url, password).await?),
            Engine::Redis => Self::Redis(redis::Redis::connect(url, password).await?),
            Engine::Qdrant => Self::Qdrant(qdrant::Qdrant::connect(url, password).await?),
            Engine::Sqlite => Self::Sqlite(sqlite::Sqlite::connect(url, password).await?),
            Engine::MongoDb => Self::MongoDb(mongodb::MongoDb::connect(url, password).await?),
            Engine::SqlServer => Self::SqlServer(sqlserver::SqlServer::connect(url, password).await?),
            Engine::Cassandra => Self::Cassandra(cassandra::Cassandra::connect(url, password).await?),
            Engine::Elasticsearch => {
                Self::Elasticsearch(elasticsearch::Elasticsearch::connect(url, password).await?)
            }
        })
    }

    pub fn engine(&self) -> Engine {
        match self {
            Self::Postgres(_) => Engine::Postgres,
            Self::MySql(_) => Engine::MySql,
            Self::ClickHouse(_) => Engine::ClickHouse,
            Self::Redis(_) => Engine::Redis,
            Self::Qdrant(_) => Engine::Qdrant,
            Self::Sqlite(_) => Engine::Sqlite,
            Self::MongoDb(_) => Engine::MongoDb,
            Self::SqlServer(_) => Engine::SqlServer,
            Self::Cassandra(_) => Engine::Cassandra,
            Self::Elasticsearch(_) => Engine::Elasticsearch,
        }
    }

    /// Whether the connection broke and only connecting again helps.
    pub fn is_closed(&self) -> bool {
        on_engine!(self, engine => engine.is_closed()) || tunnel::is_broken(self)
    }

    /// The database this connection reads. Empty when the engine has only one.
    pub async fn current_database(&self) -> Result<String> {
        on_engine!(self, engine => engine.current_database().await)
    }

    /// The databases this login may open, in name order. Empty when the engine has only one.
    pub async fn databases(&self) -> Result<Vec<String>> {
        on_engine!(self, engine => engine.databases().await)
    }

    /// Those of `databases` that a list can leave out, for an engine that always has a fixed number of them.
    pub async fn empty_databases(&self) -> Result<Vec<String>> {
        match self {
            Self::Redis(engine) => engine.empty_databases().await,
            _ => Ok(Vec::new()),
        }
    }

    /// Sorted by schema, then by name.
    pub async fn relations(&self) -> Result<Vec<Relation>> {
        on_engine!(self, engine => engine.relations().await)
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        on_engine!(self, engine => engine.open_table(relation).await)
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        guard::refuse_writes_in_filter(self.engine(), &selection.filter)?;
        on_engine!(self, engine => engine.page(table, selection, position).await)
    }

    /// Runs what the person typed and keeps at most `max_rows` rows. Refuses to change data, with
    /// `guard::NeedsApproval` when a person could allow it.
    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        guard::refuse_writes(self.engine(), statement)?;
        on_engine!(self, engine => engine.run(statement, max_rows).await)
    }

    /// Runs a statement with values in its placeholders. The values never become part of the text.
    pub async fn run_bound(
        &self,
        statement: &str,
        values: &[Option<String>],
        max_rows: usize,
    ) -> Result<QueryResult> {
        guard::refuse_writes(self.engine(), statement)?;
        match self {
            Self::Postgres(engine) => engine.run_bound(statement, values, max_rows).await,
            Self::MySql(engine) => engine.run_bound(statement, values, max_rows).await,
            Self::Sqlite(engine) => engine.run_bound(statement, values, max_rows).await,
            _ => bail!(said!("%{engine} takes no parameters here", engine = self.engine().label())),
        }
    }

    // Changing data. Engines without this are read only, and say so.

    /// Whether the rows of this table can be changed here, and if not, why.
    pub async fn access(&self, table: &Table) -> Result<Access> {
        match self {
            Self::Postgres(engine) => engine.access(table).await,
            Self::MySql(engine) => engine.access(table).await,
            Self::Sqlite(engine) => engine.access(table).await,
            Self::Redis(engine) => engine.access(table).await,
            Self::Qdrant(engine) => engine.access(table).await,
            Self::MongoDb(engine) => engine.access(table),
            Self::ClickHouse(_) => Ok(Access::ReadOnly(tr!(
                "ClickHouse keys do not have to be unique, so nothing names a single row."
            ))),
            #[allow(unreachable_patterns, reason = "for engines that cannot change rows yet")]
            _ => Ok(Access::ReadOnly(tr!(
                "Swale cannot change %{engine} rows yet.",
                engine = self.engine().label()
            ))),
        }
    }

    /// One value without cutting it, as the text that is edited. Fails when it cannot be edited as text.
    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        match self {
            Self::Postgres(engine) => engine.whole_value(table, key, column).await,
            Self::MySql(engine) => engine.whole_value(table, key, column).await,
            Self::Sqlite(engine) => engine.whole_value(table, key, column).await,
            Self::Redis(engine) => engine.whole_value(table, key, column).await,
            Self::Qdrant(engine) => engine.whole_value(table, key, column).await,
            Self::MongoDb(engine) => engine.whole_value(table, key, column).await,
            _ => bail!(said!("Swale cannot change %{engine} rows", engine = self.engine().label())),
        }
    }

    /// The whole document or point behind a row, read again by its key. Only for engines that hold such.
    pub async fn document(&self, table: &Table, key: &[String]) -> Result<Node> {
        match self {
            Self::MongoDb(engine) => engine.document_tree(table, key).await,
            Self::Elasticsearch(engine) => engine.document_tree(table, key).await,
            Self::Qdrant(engine) => engine.point_tree(table, key).await,
            _ => bail!(said!("%{engine} holds no documents", engine = self.engine().label())),
        }
    }

    /// The points closest to the one with this key, best first.
    pub async fn similar_points(
        &self,
        table: &Table,
        key: &[String],
        vector: &Column,
    ) -> Result<QueryResult> {
        let Self::Qdrant(engine) = self else {
            bail!(said!("%{engine} holds no points", engine = self.engine().label()))
        };
        let id = key.first().context(said!("This point has no id"))?;
        similar::nearest_points(engine, table, id, vector, crate::settings::page_rows()).await
    }

    /// What a key holds. `start` comes from the page before.
    pub async fn key_content(&self, key: &str, kind: &str, start: Option<&str>) -> Result<KeyContent> {
        let Self::Redis(engine) = self else {
            bail!(said!("%{engine} holds no keys", engine = self.engine().label()))
        };
        engine.key_content(key, kind, start).await
    }

    /// What `save` sends to change the rows, in the same order.
    pub fn statements(&self, table: &Table, changes: &[Change]) -> Result<Vec<String>> {
        match self {
            Self::Postgres(_) => postgres::statements(table, changes),
            Self::MySql(_) => mysql::statements(table, changes),
            Self::Sqlite(_) => sqlite::statements(table, changes),
            Self::Redis(_) => redis::statements(table, changes),
            Self::Qdrant(_) => qdrant::statements(table, changes),
            Self::MongoDb(_) => mongodb::statements(table, changes),
            _ => bail!(said!("Swale cannot change %{engine} rows", engine = self.engine().label())),
        }
    }

    /// What becomes of the changes that were already made when a later one fails.
    pub fn undo_of_save(&self) -> Undo {
        if matches!(self.engine(), Engine::Qdrant | Engine::MongoDb) { Undo::Stays } else { Undo::RolledBack }
    }

    /// Saves everything or nothing, unless `undo_of_save` says otherwise. Fails when a row changed on the server
    /// since it was read. Returns each changed row as it is stored now, None for a deleted one and for one that cannot be found again.
    pub async fn save(
        &self,
        table: &Table,
        changes: &[Change],
        approval: Approval,
    ) -> Result<Vec<Option<Row>>> {
        let approved = approval.redeem(self)?;
        approved.covers(&self.statements(table, changes)?)?;
        let saved = self.save_approved(table, changes, &approved).await;
        approved.finish(&saved, saved.as_ref().ok().map(|rows| rows.len() as u64));
        saved
    }

    async fn save_approved(
        &self,
        table: &Table,
        changes: &[Change],
        approved: &guard::Approved,
    ) -> Result<Vec<Option<Row>>> {
        let keeping = approved.keeping()?;
        match self {
            Self::Postgres(engine) => engine.save(table, changes, keeping).await,
            Self::MySql(engine) => engine.save(table, changes, keeping).await,
            Self::Sqlite(engine) => {
                edit::save_rows(&mut engine.changing_session().await?, table, changes, keeping).await
            }
            _ if keeping.keeps() => bail!(undo::CannotBeKept::because(undo::why_no_records(self.engine()))),
            Self::Redis(engine) => engine.save(table, changes).await,
            Self::Qdrant(engine) => engine.save(table, changes).await,
            Self::MongoDb(engine) => engine.save(table, changes).await,
            _ => bail!(said!("Swale cannot change %{engine} rows", engine = self.engine().label())),
        }
    }

    /// Runs what was approved, which may change data. PostgreSQL and MySQL undo it when it hits another number of
    /// rows than the person saw.
    pub async fn run_and_change(&self, approval: Approval, max_rows: usize) -> Result<Changed> {
        let approved = approval.redeem(self)?;
        let changed = match approved.statements() {
            [statement] if approved.keeping()?.keeps() => {
                self.run_and_keep(statement, approved.rows(), approved.keeping()?).await
            }
            [statement] => self.run_approved(statement, approved.rows(), max_rows).await,
            _ => Err(anyhow!(said!("One text at a time can be run here"))),
        };
        approved.finish(&changed, changed.as_ref().ok().and_then(|changed| changed.affected_rows));
        changed
    }

    async fn run_and_keep(
        &self,
        statement: &str,
        expected_rows: Option<u64>,
        keeping: undo::Keeping<'_>,
    ) -> Result<Changed> {
        if let Some(dropped) = self.dropped_by_tool(statement) {
            let (store, tools) = (undo::Store::open_default()?, undo::dropped::Tools::of(self).await?);
            on_changing_session!(self, session => {
                undo::dropped::run(&mut session, &store, &dropped, &tools, keeping).await
            })?;
            return Ok(Changed::default());
        }
        let hit_rows = match self {
            Self::Postgres(engine) => engine.run_and_keep(statement, expected_rows, keeping).await?,
            Self::MySql(engine) => engine.run_and_keep(statement, expected_rows, keeping).await?,
            Self::Sqlite(engine) => {
                let mut session = engine.changing_session().await?;
                undo::keeping::run_statement(&mut session, statement, expected_rows, keeping).await?
            }
            _ => bail!(undo::CannotBeKept::because(undo::why_no_records(self.engine()))),
        };
        Ok(Changed { affected_rows: hit_rows, ..Changed::default() })
    }

    /// What only the engine's own backup can bring back.
    fn dropped_by_tool(&self, statement: &str) -> Option<DropStatement> {
        let engine = self.engine();
        DropStatement::read(engine, statement).filter(|_| matches!(engine, Engine::Postgres | Engine::MySql))
    }

    async fn outlook_of_drop(&self, dropped: &DropStatement) -> Result<Outlook> {
        let (store, tools) = (undo::Store::open_default()?, undo::dropped::Tools::of(self).await?);
        on_changing_session!(self, session => {
            undo::dropped::outlook(&mut session, &store, dropped, &tools).await
        })
    }

    /// Whether these changes can be taken back later. Only reads.
    pub async fn outlook_of_changes(&self, table: &Table, changes: &[Change]) -> Outlook {
        self.outlook(undo::keeping::Wanted::Changes(table, changes)).await
    }

    pub async fn outlook_of_statement(&self, statement: &str) -> Outlook {
        if let Some(dropped) = undo::statement::DroppedColumn::read(self.engine(), statement) {
            return self.outlook(undo::keeping::Wanted::Column(&dropped)).await;
        }
        if let Some(dropped) = self.dropped_by_tool(statement) {
            return self.outlook_of_drop(&dropped).await.unwrap_or_else(undo::why_not);
        }
        if let (Engine::Sqlite, Some(DropStatement::Table(written))) =
            (self.engine(), DropStatement::read(self.engine(), statement))
        {
            return self.outlook(undo::keeping::Wanted::FileTable(&written)).await;
        }
        match undo::statement::Simple::read(self.engine(), statement) {
            Ok(simple) => self.outlook(undo::keeping::Wanted::Statement(&simple)).await,
            Err(error) => undo::why_not(error),
        }
    }

    async fn outlook(&self, wanted: undo::keeping::Wanted<'_>) -> Outlook {
        /// The person waits for the review meanwhile.
        const LOOK_AT_MOST: Duration = Duration::from_secs(15);
        match tokio::time::timeout(LOOK_AT_MOST, self.look(wanted)).await {
            Ok(looked) => looked.unwrap_or_else(undo::why_not),
            Err(_) => Outlook::lost(tr!("The server did not say in time what has to be kept.")),
        }
    }

    async fn look(&self, wanted: undo::keeping::Wanted<'_>) -> Result<Outlook> {
        let store = undo::Store::open_default()?;
        match self {
            Self::Postgres(engine) => {
                undo::keeping::outlook(&mut engine.changing_session().await?, &store, wanted).await
            }
            Self::MySql(engine) => {
                undo::keeping::outlook(&mut engine.changing_session().await?, &store, wanted).await
            }
            Self::Sqlite(engine) => {
                undo::keeping::outlook(&mut engine.changing_session().await?, &store, wanted).await
            }
            _ => Ok(Outlook::lost(undo::why_no_records(self.engine()))),
        }
    }

    /// What can become of an earlier change now, and the exact statements for it. Only reads.
    pub async fn look_back(&self, id: &str) -> Result<LookedBack> {
        self.look_back_as(id, None).await
    }

    /// `new_name` is for a deleted database whose own name is taken.
    pub async fn look_back_as(&self, id: &str, new_name: Option<&str>) -> Result<LookedBack> {
        let store = undo::Store::open_default()?;
        on_changing_session!(self, session => {
            let (verdict, way) = undo::back::look(&mut session, &store, id, new_name).await?;
            let way = way.map(|way| {
                let preview = undo::back::preview(session.dialect(), &way)?;
                Ok::<_, anyhow::Error>((way, preview))
            });
            Ok((verdict, way.transpose()?))
        })
    }

    /// Takes back what `look_back` found. Fails without changing anything when a row changed in the meantime.
    pub async fn go_back(&self, way: &Way, preview: &Preview, approval: Approval) -> Result<u64> {
        let approved = approval.redeem(self)?;
        approved.covers_with_more(&preview.shown, preview.more())?;
        let gone_back = self.go_back_approved(way, preview, &approved).await;
        approved.finish(&gone_back, gone_back.as_ref().ok().copied());
        gone_back
    }

    async fn go_back_approved(
        &self,
        way: &Way,
        preview: &Preview,
        approved: &guard::Approved,
    ) -> Result<u64> {
        let place = approved.place();
        let is_same_place = way.connection_id == place.connection.id && way.database == place.database;
        ensure!(is_same_place, said!("This change was made in another database, so nothing was undone"));
        let store = undo::Store::open_default()?;
        let keeping = approved.keeping()?;
        let tools = if way.needs_tools() { Some(undo::dropped::Tools::of(self).await?) } else { None };
        on_changing_session!(self, session => {
            undo::back::go(&mut session, &store, way, preview, keeping, tools.as_ref()).await
        })
    }

    /// Finds out about the changes of this connection whose end Swale did not see, for example after a crash.
    pub async fn settle_changes(&self, connection_id: &str, database: &str) -> Result<()> {
        let store = undo::Store::open_default()?;
        for entry in store.entries()? {
            let is_own = entry.connection_id == connection_id && entry.database == database;
            if is_own && entry.state == undo::State::Sent {
                on_changing_session!(self, session => undo::back::settle(&mut session, &store, &entry).await)?;
            }
        }
        Ok(())
    }

    async fn run_approved(
        &self,
        statement: &str,
        expected_rows: Option<u64>,
        max_rows: usize,
    ) -> Result<Changed> {
        match self {
            Self::Postgres(engine) => engine.run_and_change(statement, expected_rows, max_rows).await,
            Self::MySql(engine) => engine.run_and_change(statement, expected_rows, max_rows).await,
            Self::ClickHouse(engine) => engine.run_and_change(statement, max_rows).await,
            Self::Redis(engine) => engine.run_and_change(statement, max_rows).await,
            Self::Qdrant(engine) => engine.run_and_change(statement, max_rows).await,
            Self::Cassandra(engine) => engine.run_and_change(statement, max_rows).await,
            Self::Elasticsearch(engine) => engine.run_and_change(statement, max_rows).await,
            Self::Sqlite(engine) => engine.run_and_change(statement, expected_rows, max_rows).await,
            #[allow(unreachable_patterns, reason = "for engines that only read")]
            _ => bail!(said!("Swale cannot change data in %{engine} yet", engine = self.engine().label())),
        }
    }

    /// Stops what `run`, `run_and_change` or `page` is doing on the server. The connection stays usable.
    pub async fn cancel(&self) -> Result<()> {
        on_engine!(self, engine => engine.cancel().await)
    }
}
