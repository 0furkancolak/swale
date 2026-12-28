//! The databases of one connection. Each is connected when it is first opened.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use gpui_kit::Task;

use crate::{
    connection_url,
    connections::Connection,
    db::{
        Engine, Relation, Server, Table,
        details::{self, Object, ObjectCount, ObjectKind, SystemObjects},
    },
};

/// A login without a database is asked to choose one. Looking into more than these would make it wait.
const MAX_DATABASES_TO_LOOK_INTO: usize = 8;

/// What it takes to connect to any database of a server. The password stays in the keychain until then.
#[derive(Clone)]
pub struct Login {
    pub connection: Connection,
}

/// What a connection found when it opened.
pub struct Opened {
    pub server: Arc<Server>,
    /// How long the server took to answer. None for a file, and for a server that was not asked.
    pub answers_in: Option<Duration>,
    pub contents: Contents,
}

pub struct FirstOpened {
    pub login: Login,
    /// The name is empty when the engine has only one database.
    pub database: String,
    pub databases: Vec<String>,
    /// Those of them that share one row of the tree.
    pub empty_databases: Vec<String>,
    pub opened: Opened,
}

/// The names in a database.
pub struct Contents {
    /// Sorted by schema, then by name.
    pub relations: Vec<Relation>,
    /// Err when the server could not count them. The tables are still worth showing then.
    pub object_counts: Result<Vec<ObjectCount>, String>,
    /// Filled when a folder is opened.
    pub objects: HashMap<(String, ObjectKind), ObjectList>,
    /// By the id of the table, filled when it is opened in the tree.
    pub columns: HashMap<String, ColumnList>,
    /// None unless the person wants to see them.
    pub system: Option<SystemObjects>,
}

pub enum ColumnList {
    Loading { _task: Task<()> },
    Loaded(Box<Table>),
    Failed(String),
}

pub enum ObjectList {
    Loading { _task: Task<()> },
    Loaded(Vec<Object>),
    Failed(String),
}

pub enum Progress {
    Idle,
    Connecting { _task: Task<()> },
    Failed(String),
}

pub struct Database {
    /// Empty when the engine has only one.
    pub name: String,
    /// Shares one row with the others that have nothing in them.
    pub is_empty: bool,
    pub server: Option<Arc<Server>>,
    pub answers_in: Option<Duration>,
    /// Kept when the connection closes, so the tree stays as it was.
    pub contents: Option<Contents>,
    pub progress: Progress,
    /// Grows with every use of any database, so the smallest was used the longest ago.
    pub last_use: usize,
}

impl Database {
    pub fn new(name: String) -> Self {
        Self {
            name,
            is_empty: false,
            server: None,
            answers_in: None,
            contents: None,
            progress: Progress::Idle,
            last_use: 0,
        }
    }

    /// None when it was never opened, was closed to save memory, or broke.
    pub fn connected_server(&self) -> Option<Arc<Server>> {
        self.server.clone().filter(|server| !server.is_closed())
    }
}

impl Contents {
    pub fn new(relations: Vec<Relation>, object_counts: Result<Vec<ObjectCount>, String>) -> Self {
        Self { relations, object_counts, objects: HashMap::new(), columns: HashMap::new(), system: None }
    }

    pub async fn read(server: &Server) -> Result<Self> {
        let (relations, object_counts) = tokio::join!(server.relations(), details::count_objects(server));
        Ok(Self::new(relations?, object_counts.map_err(|error| format!("{error:#}"))))
    }
}

impl Login {
    pub async fn connect(&self, database: &str) -> Result<Arc<Server>> {
        self.connection.open(database).await
    }

    pub async fn open(&self, database: &str) -> Result<Opened> {
        let server = self.connect(database).await?;
        let contents = Contents::read(&server).await?;
        let answers_in = time_answer(&server).await;
        Ok(Opened { server, answers_in, contents })
    }

    /// Opens the database in the URL, or else the one that was used last.
    pub async fn open_first(self, last_database: String) -> Result<FirstOpened> {
        let is_in_url =
            connection_url::parse(&self.connection.url).is_some_and(|parsed| !parsed.url.database.is_empty());
        let last = if is_in_url || last_database.is_empty() {
            None
        } else {
            // It may be gone since.
            self.connect(&last_database).await.ok()
        };
        let names_database = is_in_url || last.is_some();
        let mut server = match last {
            Some(server) => server,
            None => self.connect("").await?,
        };
        // Together, because each answer on its own takes a whole trip to the server.
        let (current, databases, empty_databases) =
            tokio::join!(server.current_database(), server.databases(), server.empty_databases());
        let (mut current, databases) = (current?, databases?);
        // Without the answer every database has a row of its own.
        let empty_databases = empty_databases.unwrap_or_default();
        // Without a name these list the tables of every database at once.
        let lists_everything =
            matches!(server.engine(), Engine::MySql | Engine::ClickHouse | Engine::Cassandra);
        if lists_everything && !names_database {
            let chosen = databases.iter().find(|name| **name == current).or(databases.first());
            if let Some(chosen) = chosen {
                server = self.connect(chosen).await?;
                current = chosen.clone();
            }
        }
        let contents = Contents::read(&server).await?;
        let answers_in = time_answer(&server).await;
        let mut opened = Opened { server, answers_in, contents };
        if !names_database
            && opened.contents.relations.is_empty()
            && let Some((name, with_tables)) = self.only_one_with_tables(&databases, &current).await
        {
            (current, opened) = (name, with_tables);
        }
        Ok(FirstOpened { login: self, database: current, databases, empty_databases, opened })
    }

    /// None when several have tables, or none. One that cannot be opened does not count.
    async fn only_one_with_tables(&self, databases: &[String], empty: &str) -> Option<(String, Opened)> {
        let others: Vec<&String> = databases.iter().filter(|name| *name != empty).collect();
        if others.len() > MAX_DATABASES_TO_LOOK_INTO {
            return None;
        }
        let mut found = None;
        for name in others {
            let Ok(opened) = self.open(name).await else { continue };
            if opened.contents.relations.is_empty() {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some((name.clone(), opened));
        }
        found
    }
}

async fn time_answer(server: &Server) -> Option<Duration> {
    let engine = server.engine();
    if engine.is_file() || !engine.speaks_sql() {
        return None;
    }
    // The first answer also pays for what the server prepares for a new session.
    server.run("SELECT 1", 1).await.ok()?;
    let asked = Instant::now();
    server.run("SELECT 1", 1).await.ok()?;
    Some(asked.elapsed())
}
