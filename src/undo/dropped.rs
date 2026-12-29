//! Keeps a table or a database that is dropped as a backup of the engine's own tool, and brings it back.
//!
//! PostgreSQL drops a table in a transaction. What an engine cannot take back is first renamed, so nobody writes into
//! it, then copied, and dropped only when the copy is complete.

use std::{collections::HashSet, io, sync::Mutex};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    CannotBeKept, Loss, Outlook, Proof,
    back::{CHANGED_MEANWHILE, OtherShape, Preview, Previewing},
    keeping::{Keeping, OwnRecord, end},
    record::Header,
    statement::{end_of_name, find_table, name_parts},
    store::{Entry, Store, describe, size},
    structure::Structure,
};
use crate::{
    db::{
        Engine, Server,
        edit::{Dialect, SqlSession},
    },
    guard::{Token, read_tokens},
    secrets::Secret,
    transfer::{
        prompted::{self, Pipe},
        tools::{self, Login, Task},
    },
};

/// Begins the name of what is about to be dropped, or came back but is not complete yet.
const HIDDEN: &str = "swale_undo_";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Object {
    Table { schema: String, name: String },
    Schema { name: String },
    Database { name: String },
}

/// What a record says about something that was dropped. The output of the tool follows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedObject {
    pub object: Object,
    /// The name it has in the backup, when it was renamed before.
    hidden_name: Option<String>,
    /// For the review: how it is made again.
    definition: String,
}

impl DroppedObject {
    pub(super) fn renamed(&self) -> Option<Renamed> {
        let hidden_name = self.hidden_name.clone()?;
        Some(Renamed { object: self.object.clone(), hidden_name })
    }
}

/// Stands in the listing before the name changes, so a crash cannot make anybody lose a database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Renamed {
    pub object: Object,
    pub hidden_name: String,
}

/// `DROP TABLE name`, `DROP SCHEMA name` or `DROP DATABASE name` and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropStatement {
    /// The name as it is written.
    Table(String),
    /// The name as the server has it.
    Schema { name: String, is_cascade: bool },
    /// The name as the server has it.
    Database(String),
}

impl DropStatement {
    /// None for every other statement, also for one that drops more.
    pub fn read(engine: Engine, text: &str) -> Option<Self> {
        let mut tokens = read_tokens(engine, text)?;
        while tokens.last().is_some_and(|(token, _)| token.is(';')) {
            tokens.pop();
        }
        let is_at =
            |index: usize, word: &str| tokens.get(index).is_some_and(|(token, _)| token.is_word(word));
        if !is_at(0, "DROP") {
            return None;
        }
        let end = end_of_name(&tokens, 2)?;
        let written = super::statement::between(text, &tokens, 2, end);
        let is_restricted = end + 1 == tokens.len() && is_at(end, "RESTRICT");
        let is_cascade = end + 1 == tokens.len() && is_at(end, "CASCADE");
        if is_at(1, "TABLE") && (end == tokens.len() || is_restricted) {
            return Some(Self::Table(written.to_owned()));
        }
        let is_schema = is_at(1, "SCHEMA") && engine == Engine::Postgres;
        let is_whole = end == 3 && (end == tokens.len() || is_schema && (is_cascade || is_restricted));
        if !is_whole || !(is_schema || is_at(1, "DATABASE")) {
            return None;
        }
        let name = match &tokens[2].0 {
            Token::Word(_) if engine == Engine::Postgres => written.to_lowercase(),
            _ => name_parts(engine, written)?.pop()?,
        };
        Some(if is_schema { Self::Schema { name, is_cascade } } else { Self::Database(name) })
    }
}

/// The programs of the engine, and how they log in to the server of a session.
pub struct Tools<'a> {
    /// Sees the server as everybody else does, from outside the transaction that drops.
    server: &'a Server,
    login: Login,
    password: Option<Secret>,
    server_version: u32,
}

impl<'a> Tools<'a> {
    pub async fn of(server: &'a Server) -> Result<Self> {
        let (login, password) = Login::of(server).await?;
        let (server_version, _) = tools::version(server).await?;
        Ok(Self { server, login, password: password.map(Secret::new), server_version })
    }

    /// Fails with what has to be installed.
    async fn find(&self, task: Task) -> Result<tools::Tool> {
        let (login, version) = (self.login.clone(), self.server_version);
        tokio::task::spawn_blocking(move || tools::find_tool(&login, version, task)).await?
    }

    async fn check(&self) -> Result<()> {
        for task in [Task::BackUp, Task::Restore] {
            self.find(task).await.map_err(|error| CannotBeKept::because(format!("{error:#}")))?;
        }
        Ok(())
    }

    fn login_arguments(&self, database: &str) -> Vec<String> {
        let engine = self.login.engine();
        let mut arguments = match engine {
            Engine::Postgres => self.login.on_database(database).postgres_arguments(),
            _ => self.login.mysql_arguments(),
        };
        match (engine, &self.password) {
            // Nobody is there to answer.
            (Engine::Postgres, None) => arguments.push("--no-password".to_owned()),
            // Without a value it asks on its terminal, where `prompted` answers.
            (Engine::MySql, Some(_)) => arguments.push("--password".to_owned()),
            _ => {}
        }
        arguments
    }

    /// Runs one of the programs and hands `data` through it.
    async fn run<T: Send + 'static>(
        &self,
        task: Task,
        arguments: Vec<String>,
        mut data: T,
        pipe: impl for<'data> FnOnce(&'data mut T) -> Pipe<'data> + Send + 'static,
    ) -> Result<T> {
        let tool = self.find(task).await?;
        let password = self.password.clone();
        let ran = tokio::task::spawn_blocking(move || {
            let password = password.as_ref().map(Secret::expose);
            // shortcut: Stop does not end the program, upgrade when a copy can be stopped in the window.
            prompted::run(tool.path.as_os_str(), &arguments, password, pipe(&mut data), || false)?;
            anyhow::Ok(data)
        });
        ran.await?.map_err(|error| match error.downcast::<io::Error>() {
            // The limit, or a full disk.
            Ok(error) => describe(error),
            Err(error) => error,
        })
    }

    /// Writes the whole object into the record.
    async fn back_up(&self, object: &Object, record: OwnRecord) -> Result<OwnRecord> {
        let copied = self.run(Task::BackUp, self.back_up_arguments(object), record, |record| {
            Pipe::Output(record.output())
        });
        copied.await.map_err(not_copied)
    }

    fn back_up_arguments(&self, object: &Object) -> Vec<String> {
        let engine = self.login.engine();
        let mut arguments = match object {
            Object::Database { name } => self.login_arguments(name),
            _ => self.login_arguments(&self.login.database),
        };
        if engine == Engine::Postgres {
            // Waits for nobody forever while the table is locked.
            arguments.extend(["--format=custom", "--lock-wait-timeout=10s"].map(str::to_owned));
            arguments.push(match object {
                Object::Database { .. } => "--create".to_owned(),
                _ => pattern(object),
            });
            return arguments;
        }
        arguments.extend(
            [
                "--single-transaction",
                "--skip-lock-tables",
                "--skip-add-locks",
                // Coming back never drops anything.
                "--skip-add-drop-table",
                "--hex-blob",
                "--triggers",
                "--no-tablespaces",
                "--default-character-set=utf8mb4",
            ]
            .map(str::to_owned),
        );
        if !self.login.is_mariadb() {
            arguments.extend(["--set-gtid-purged=OFF", "--column-statistics=0"].map(str::to_owned));
        }
        if let Object::Table { schema, name } = object {
            arguments.extend(["--".to_owned(), schema.clone(), name.clone()]);
        }
        arguments
    }

    /// How PostgreSQL itself would write it, for the review.
    async fn definition(&self, object: &Object) -> Result<String> {
        let mut arguments = self.login_arguments(&self.login.database);
        arguments.extend(["--schema-only".to_owned(), "--lock-wait-timeout=10s".to_owned()]);
        arguments.push(pattern(object));
        let output =
            self.run(Task::BackUp, arguments, Vec::new(), |output: &mut Vec<u8>| Pipe::Output(output));
        let output = String::from_utf8(output.await.map_err(not_copied)?)?;
        // Before that are settings, and after it commands of `psql`.
        let start = output.find("CREATE ").unwrap_or(0);
        let lines = output[start..].lines().filter(|line| {
            !line.is_empty()
                && !line.starts_with("--")
                && !line.starts_with("SET ")
                && !line.starts_with('\\')
        });
        Ok(lines.collect::<Vec<_>>().join("\n"))
    }

    /// Hands a finished record to the program that brings it back.
    async fn restore(&self, store: &Store, id: &str, object: &Object) -> Result<()> {
        let mut arguments = self.login_arguments(&self.login.database);
        match (self.login.engine(), object) {
            (Engine::Postgres, Object::Table { .. } | Object::Schema { .. }) => {
                arguments.extend(["--exit-on-error", "--single-transaction"].map(str::to_owned));
            }
            (Engine::Postgres, Object::Database { .. }) => {
                arguments.extend(["--exit-on-error", "--create"].map(str::to_owned));
            }
            (_, Object::Table { schema, .. }) => {
                // Without this a line of a text could be read as a command of the program.
                arguments.extend(["--binary-mode", "--default-character-set=utf8mb4"].map(str::to_owned));
                arguments.push(format!("--database={schema}"));
            }
            _ => bail!(said!("Swale cannot bring this back")),
        }
        self.read_record(store, id, arguments).await
    }

    /// Goes through the whole backup without writing it anywhere.
    async fn check_backup(&self, store: &Store, id: &str) -> Result<()> {
        if self.login.engine() == Engine::Postgres {
            return self.read_record(store, id, vec!["--file=/dev/null".to_owned()]).await;
        }
        // The program writes this line last.
        const END: &[u8] = b"-- Dump completed";
        let mut backup = open_backup(store, id)?;
        let has_end = tokio::task::spawn_blocking(move || -> io::Result<bool> {
            let mut last = Vec::new();
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let read = io::Read::read(&mut backup, &mut buffer)?;
                if read == 0 {
                    return Ok(last.windows(END.len()).any(|part| part == END));
                }
                last.extend_from_slice(&buffer[..read]);
                last.drain(..last.len().saturating_sub(200));
            }
        });
        ensure!(has_end.await??, said!("The copy has no end"));
        Ok(())
    }

    async fn read_record(&self, store: &Store, id: &str, arguments: Vec<String>) -> Result<()> {
        let backup = open_backup(store, id)?;
        self.run(Task::Restore, arguments, backup, |backup| Pipe::Input(backup)).await?;
        Ok(())
    }
}

/// The part of a record behind its first line.
fn open_backup(store: &Store, id: &str) -> Result<super::store::Reader> {
    let mut backup = store.read(id)?;
    backup.line::<Header>()?.context(said!("The record of this change is empty"))?;
    Ok(backup)
}

/// The quotes make every sign in the name stand for itself.
fn exactly(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Picks this table or schema for the program.
fn pattern(object: &Object) -> String {
    match object {
        Object::Table { schema, name } => format!("--table={}.{}", exactly(schema), exactly(name)),
        Object::Schema { name } | Object::Database { name } => format!("--schema={}", exactly(name)),
    }
}

fn not_copied(error: anyhow::Error) -> anyhow::Error {
    if error.is::<CannotBeKept>() {
        return error;
    }
    CannotBeKept::because(tr!("The copy failed: %{error}", error = format!("{error:#}"))).into()
}

fn text(engine: Engine, text: &str) -> String {
    let text = if engine == Engine::MySql { text.replace('\\', "\\\\") } else { text.to_owned() };
    format!("'{}'", text.replace('\'', "''"))
}

impl Object {
    fn name(&self) -> &str {
        match self {
            Self::Table { name, .. } | Self::Schema { name } | Self::Database { name } => name,
        }
    }

    pub fn is_database(&self) -> bool {
        matches!(self, Self::Database { .. })
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Table { .. } => "table",
            Self::Schema { .. } => "schema",
            Self::Database { .. } => "database",
        }
    }

    /// The same thing under another name.
    fn called(&self, name: &str) -> Self {
        match self {
            Self::Table { schema, .. } => Self::Table { schema: schema.clone(), name: name.to_owned() },
            Self::Schema { .. } => Self::Schema { name: name.to_owned() },
            Self::Database { .. } => Self::Database { name: name.to_owned() },
        }
    }

    pub(super) fn quoted(&self, dialect: &impl Dialect) -> String {
        match self {
            Self::Table { schema, name } => {
                format!("{}.{}", dialect.identifier(schema), dialect.identifier(name))
            }
            Self::Schema { name } | Self::Database { name } => dialect.identifier(name),
        }
    }

    pub(super) fn drop_statement(&self, dialect: &impl Dialect) -> String {
        let quoted = self.quoted(dialect);
        match self {
            Self::Table { .. } => format!("DROP TABLE {quoted}"),
            // It came back with everything in it.
            Self::Schema { .. } => format!("DROP SCHEMA {quoted} CASCADE"),
            Self::Database { .. } => format!("DROP DATABASE {quoted}"),
        }
    }

    fn rename_statement(&self, dialect: &impl Dialect, new_name: &str) -> String {
        let new_name = dialect.identifier(new_name);
        match (self, dialect.engine()) {
            (Self::Database { .. }, _) => {
                format!("ALTER DATABASE {} RENAME TO {new_name}", self.quoted(dialect))
            }
            (Self::Schema { .. }, _) => {
                format!("ALTER SCHEMA {} RENAME TO {new_name}", self.quoted(dialect))
            }
            // A name without a schema would mean the current database.
            (Self::Table { schema, .. }, Engine::MySql) => {
                format!("RENAME TABLE {} TO {}.{new_name}", self.quoted(dialect), dialect.identifier(schema))
            }
            _ => format!("ALTER TABLE {} RENAME TO {new_name}", self.quoted(dialect)),
        }
    }

    /// Also when something else has this name, such as a view.
    async fn exists(&self, session: &mut impl SqlSession) -> Result<bool> {
        let engine = session.dialect().engine();
        let question = match (self, engine) {
            (Self::Database { name }, Engine::Postgres) => {
                format!("SELECT 1 FROM pg_database WHERE datname = {}", text(engine, name))
            }
            (Self::Schema { name }, Engine::Postgres) => {
                format!("SELECT 1 FROM pg_namespace WHERE nspname = {}", text(engine, name))
            }
            (Self::Table { schema, name }, Engine::Postgres) => format!(
                "SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = {0} AND c.relname = {1}
                 UNION ALL SELECT 1 FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace
                 WHERE n.nspname = {0} AND t.typname = {1}",
                text(engine, schema),
                text(engine, name)
            ),
            (Self::Table { schema, name }, Engine::MySql) => format!(
                "SELECT 1 FROM information_schema.TABLES WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {}",
                text(engine, schema),
                text(engine, name)
            ),
            _ => bail!(said!("Swale cannot look for this in %{engine}", engine = engine.label())),
        };
        Ok(!session.rows(&question).await?.is_empty())
    }
}

/// What a drop hits, looked up on the server.
struct Target {
    object: Object,
    bytes: u64,
    /// For the review, when it cannot be kept.
    lost: String,
}

impl Target {
    /// Fails with `CannotBeKept` for whatever the tool would not bring back as it was.
    async fn find(session: &mut impl SqlSession, statement: &DropStatement) -> Result<Self> {
        let engine = session.dialect().engine();
        match (statement, engine) {
            (DropStatement::Table(written), Engine::Postgres) => postgres_table(session, written).await,
            (DropStatement::Table(written), Engine::MySql) => mysql_table(session, written).await,
            (DropStatement::Schema { name, .. }, Engine::Postgres) => postgres_schema(session, name).await,
            (DropStatement::Database(name), Engine::Postgres) => postgres_database(session, name).await,
            _ => bail!(CannotBeKept::because(tr!(
                "Swale cannot bring back a deleted database in %{engine} yet.",
                engine = engine.label()
            ))),
        }
    }
}

/// The first cell of an answer is why the object cannot be kept, or empty, and the second its size.
fn read_target(object: Object, answer: Option<crate::db::Row>, lost: &str) -> Result<Target> {
    let name = object.name().to_owned();
    let answer = answer.with_context(|| CannotBeKept::because(tr!("%{name} no longer exists.", name)))?;
    let cell = |index: usize| answer.get(index).and_then(Option::as_deref).unwrap_or_default();
    if !cell(0).is_empty() {
        bail!(CannotBeKept::because(format!("{name} {}", tr!(cell(0)))));
    }
    let bytes = cell(1).parse().context(said!("The server did not tell a size"))?;
    Ok(Target { object, bytes, lost: format!("{} {name}, {}", tr!(lost), size(bytes)) })
}

async fn postgres_table(session: &mut impl SqlSession, written: &str) -> Result<Target> {
    let (schema, name) = find_table(session, written).await?;
    let question = format!(
        "SELECT CASE
            WHEN version() !~ '^PostgreSQL' THEN 'is on a server that is not PostgreSQL itself.'
            WHEN c.relkind <> 'r' OR c.relpersistence = 't' THEN 'is not a plain table.'
            WHEN c.relispartition OR EXISTS (SELECT 1 FROM pg_inherits WHERE c.oid IN (inhrelid, inhparent))
                THEN 'belongs together with other tables.'
            WHEN EXISTS (SELECT 1 FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = c.oid
                         AND deptype = 'e') THEN 'belongs to an extension.'
            WHEN EXISTS (SELECT 1 FROM pg_publication_rel WHERE prrelid = c.oid) THEN 'is in a publication.'
            WHEN EXISTS (SELECT 1 FROM pg_statistic_ext WHERE stxrelid = c.oid) THEN 'has statistics of its own.'
            ELSE '' END, pg_total_relation_size(c.oid)
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = {} AND c.relname = {}",
        text(Engine::Postgres, &schema),
        text(Engine::Postgres, &name)
    );
    let answer = session.rows(&question).await?.pop();
    read_target(Object::Table { schema, name }, answer, phrase!("The table"))
}

async fn mysql_table(session: &mut impl SqlSession, written: &str) -> Result<Target> {
    let (schema, name) = find_table(session, written).await?;
    // The program rounds these.
    let question = format!(
        "SELECT CASE WHEN t.TABLE_TYPE <> 'BASE TABLE' OR t.ENGINE <> 'InnoDB' THEN 'is not a plain InnoDB table.'
                     WHEN EXISTS (SELECT 1 FROM information_schema.COLUMNS c WHERE c.TABLE_SCHEMA = t.TABLE_SCHEMA
                                  AND c.TABLE_NAME = t.TABLE_NAME AND c.DATA_TYPE = 'float')
                        THEN 'has a FLOAT column, whose values the backup would round.'
                     WHEN EXISTS (SELECT 1 FROM information_schema.KEY_COLUMN_USAGE k
                                  WHERE k.REFERENCED_TABLE_SCHEMA = t.TABLE_SCHEMA
                                  AND k.REFERENCED_TABLE_NAME = t.TABLE_NAME
                                  AND (k.TABLE_SCHEMA <> t.TABLE_SCHEMA OR k.TABLE_NAME <> t.TABLE_NAME))
                        THEN 'has rows that other tables refer to.'
                     ELSE '' END, coalesce(t.DATA_LENGTH, 0)
         FROM information_schema.TABLES t WHERE t.TABLE_SCHEMA = {} AND t.TABLE_NAME = {}",
        text(Engine::MySql, &schema),
        text(Engine::MySql, &name)
    );
    let answer = session.rows(&question).await?.pop();
    read_target(Object::Table { schema, name }, answer, phrase!("The table"))
}

async fn postgres_schema(session: &mut impl SqlSession, name: &str) -> Result<Target> {
    // The program treats `public` as something that every database has, and does not write it down.
    let question = format!(
        "SELECT CASE
            WHEN version() !~ '^PostgreSQL' THEN 'is on a server that is not PostgreSQL itself.'
            WHEN n.nspname IN ('public', 'information_schema') OR n.nspname LIKE 'pg\\_%'
                THEN 'is a schema that PostgreSQL makes itself.'
            WHEN EXISTS (SELECT 1 FROM pg_depend WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e'
                         AND classid = 'pg_namespace'::regclass AND objid = n.oid)
                OR EXISTS (SELECT 1 FROM pg_extension WHERE extnamespace = n.oid) THEN 'belongs to an extension.'
            WHEN EXISTS (SELECT 1 FROM pg_inherits i JOIN pg_class child ON child.oid = i.inhrelid
                         JOIN pg_class parent ON parent.oid = i.inhparent
                         WHERE (child.relnamespace = n.oid) <> (parent.relnamespace = n.oid))
                THEN 'has tables that belong together with tables of another schema.'
            ELSE '' END,
            (SELECT coalesce(sum(pg_total_relation_size(c.oid)), 0)::bigint FROM pg_class c
             WHERE c.relnamespace = n.oid AND c.relkind IN ('r', 'm'))
         FROM pg_namespace n WHERE n.nspname = {}",
        text(Engine::Postgres, name)
    );
    let answer = session.rows(&question).await?.pop();
    read_target(Object::Schema { name: name.to_owned() }, answer, phrase!("Everything in the schema"))
}

/// Marks of all definitions of a database: first of those in the schema, then of the others. A mark changes with
/// every definition that is made, changed or dropped.
fn definitions(schema: &str) -> String {
    let of_a_table = "IN (SELECT oid FROM pg_class WHERE relnamespace = s.oid)";
    const IN_A_SCHEMA: [(&str, &str); 14] = [
        ("pg_class", "relnamespace"),
        ("pg_proc", "pronamespace"),
        ("pg_type", "typnamespace"),
        ("pg_constraint", "connamespace"),
        ("pg_operator", "oprnamespace"),
        ("pg_opclass", "opcnamespace"),
        ("pg_opfamily", "opfnamespace"),
        ("pg_collation", "collnamespace"),
        ("pg_conversion", "connamespace"),
        ("pg_ts_config", "cfgnamespace"),
        ("pg_ts_dict", "dictnamespace"),
        ("pg_ts_parser", "prsnamespace"),
        ("pg_ts_template", "tmplnamespace"),
        ("pg_statistic_ext", "stxnamespace"),
    ];
    // Each with the condition that says that it is in the schema.
    let others = [
        ("pg_attrdef", format!("adrelid {of_a_table}")),
        ("pg_rewrite", format!("ev_class {of_a_table}")),
        ("pg_policy", format!("polrelid {of_a_table}")),
        // Those that a foreign key needs come and go with it, also on the other table.
        (
            "(SELECT oid, xmin, tgrelid FROM pg_trigger WHERE NOT tgisinternal)",
            format!("tgrelid {of_a_table}"),
        ),
        // The program leaves these out, so they count as something outside that has to stay.
        ("pg_publication_rel", "false".to_owned()),
        ("pg_default_acl", "false".to_owned()),
        ("pg_extension", "false".to_owned()),
        ("pg_event_trigger", "false".to_owned()),
        ("pg_cast", "false".to_owned()),
        ("pg_language", "false".to_owned()),
        ("pg_transform", "false".to_owned()),
        ("pg_am", "false".to_owned()),
    ];
    let in_a_schema = IN_A_SCHEMA.map(|(catalog, column)| {
        // PostgreSQL makes and drops these by itself, and temporary tables come and go.
        let catalog = format!(
            "(SELECT c.oid, c.xmin, c.{column} FROM {catalog} c JOIN pg_namespace own ON own.oid = c.{column}
              WHERE own.nspname !~ '^pg_(toast|temp)')"
        );
        (catalog, format!("{column} = s.oid"))
    });
    let others = others.map(|(catalog, is_inside)| (catalog.to_owned(), is_inside));
    let parts = in_a_schema.iter().chain(&others).enumerate().map(|(index, (catalog, is_inside))| {
        format!("SELECT {index} AS part, d.oid, d.xmin::text AS mark, {is_inside} AS is_inside FROM {catalog} d, s")
    });
    format!(
        "WITH s AS (SELECT coalesce((SELECT oid FROM pg_namespace WHERE nspname = {}), 0) AS oid),
            a AS (SELECT attrelid AS oid, string_agg(attnum || ':' || xmin::text, ',' ORDER BY attnum) AS mark
                  FROM pg_attribute WHERE attnum > 0 GROUP BY attrelid),
            d AS ({} UNION ALL
                  SELECT 100, a.oid, a.mark, c.relnamespace = s.oid FROM a JOIN pg_class c ON c.oid = a.oid
                    JOIN pg_namespace own ON own.oid = c.relnamespace, s
                  WHERE own.nspname !~ '^pg_(toast|temp)')
         SELECT coalesce(md5(string_agg(part || '/' || oid || '/' || mark, ' ' ORDER BY part, oid)
                    FILTER (WHERE is_inside)), ''),
                coalesce(md5(string_agg(part || '/' || oid || '/' || mark, ' ' ORDER BY part, oid)
                    FILTER (WHERE NOT is_inside)), '')
         FROM d",
        text(Engine::Postgres, schema),
        parts.collect::<Vec<_>>().join(" UNION ALL ")
    )
}

struct Definitions {
    inside: String,
    outside: String,
}

fn read_definitions(rows: Vec<crate::db::Row>) -> Result<Definitions> {
    let row = rows.into_iter().next().context(said!("The server did not describe the schema"))?;
    let mut cells = row.into_iter().map(Option::unwrap_or_default);
    Ok(Definitions { inside: cells.next().unwrap_or_default(), outside: cells.next().unwrap_or_default() })
}

async fn postgres_database(session: &mut impl SqlSession, name: &str) -> Result<Target> {
    let question = format!(
        "SELECT CASE
            WHEN version() !~ '^PostgreSQL' THEN 'is on a server that is not PostgreSQL itself.'
            WHEN d.datname = current_database() THEN 'is the database of this connection. Open another one first.'
            WHEN d.datistemplate OR NOT d.datallowconn THEN 'is a template, or accepts no connections.'
            WHEN EXISTS (SELECT 1 FROM pg_subscription WHERE subdbid = d.oid) THEN 'has subscriptions.'
            WHEN EXISTS (SELECT 1 FROM pg_replication_slots s WHERE s.database = d.datname)
                THEN 'has replication slots.'
            ELSE '' END, pg_database_size(d.oid)
         FROM pg_database d WHERE d.datname = {}",
        text(Engine::Postgres, name)
    );
    let answer = session.rows(&question).await?.pop();
    read_target(Object::Database { name: name.to_owned() }, answer, phrase!("The database"))
}

/// What the review can promise. Only reads.
pub async fn outlook(
    session: &mut impl SqlSession,
    store: &Store,
    statement: &DropStatement,
    tools: &Tools<'_>,
) -> Result<Outlook> {
    session.begin_reading().await?;
    let target = Target::find(session, statement).await;
    _ = session.rollback().await;
    let target = target?;
    tools.check().await?;
    let room = store.room()?;
    // Indexes are not copied and the rest is compressed. The writer counts again.
    if target.bytes / 4 > room {
        let reason = tr!(
            "It is %{bytes}, and there is room for %{room}.",
            bytes = size(target.bytes),
            room = size(room)
        );
        return Ok(Outlook::CannotBeUndone(Loss { reason, lost: vec![target.lost], needs_room: true }));
    }
    let mut notes = Vec::new();
    if session.dialect().engine() == Engine::MySql || target.object.is_database() {
        notes.push(tr!(
            "%{object} is copied before it is deleted, and nobody can use it meanwhile.",
            object = target.object.name()
        ));
    }
    Ok(Outlook::kept(notes))
}

/// Keeps the object and drops it, or changes nothing.
pub async fn run(
    session: &mut impl SqlSession,
    store: &Store,
    statement: &DropStatement,
    tools: &Tools<'_>,
    keeping: Keeping<'_>,
) -> Result<()> {
    keep_and_drop(session, store, statement, tools, &keeping, &[]).await
}

async fn keep_and_drop(
    session: &mut impl SqlSession,
    store: &Store,
    statement: &DropStatement,
    tools: &Tools<'_>,
    keeping: &Keeping<'_>,
    undoes: &[String],
) -> Result<()> {
    let is_undone_by_server = !matches!(statement, DropStatement::Database(_));
    if is_undone_by_server && session.dialect().engine() == Engine::Postgres {
        session.begin().await?;
        let dropped = in_transaction(session, statement, tools, keeping, undoes).await;
        return end(session, keeping, dropped.map(|proof| ((), proof))).await;
    }
    let object = Target::find(session, statement).await?.object;
    tools.check().await?;
    hide_and_drop(session, store, &object, tools, keeping, undoes).await
}

async fn in_transaction<'a>(
    session: &mut impl SqlSession,
    statement: &DropStatement,
    tools: &Tools<'_>,
    keeping: &Keeping<'a>,
    undoes: &[String],
) -> Result<Proof<'a>> {
    // The copy can take longer than the server lets a transaction rest.
    session.execute("SET LOCAL idle_in_transaction_session_timeout = 0").await?;
    let target = Target::find(session, statement).await?;
    if let DropStatement::Schema { is_cascade, .. } = statement {
        return drop_schema(session, target.object, *is_cascade, tools, keeping, undoes).await;
    }
    let quoted = target.object.quoted(session.dialect());
    // Others can still read it, as the copy does.
    session.execute(&format!("LOCK TABLE {quoted} IN EXCLUSIVE MODE")).await?;
    // It may have become another one while this waited.
    let target = Target::find(session, statement).await?;
    let definition = tools.definition(&target.object).await?;
    let dropped = DroppedObject { object: target.object.clone(), hidden_name: None, definition };
    let mut record = keeping.object_record(Structure::Dropped(dropped))?;
    if let Some(begun) = record.take() {
        record = Some(tools.back_up(&target.object, begun).await?);
    }
    let statement = target.object.drop_statement(session.dialect());
    session.execute(&statement).await?;
    keeping.finish_record(record, undoes)
}

/// The schema with all that is in it, and nothing that is in another one.
async fn drop_schema<'a>(
    session: &mut impl SqlSession,
    object: Object,
    is_cascade: bool,
    tools: &Tools<'_>,
    keeping: &Keeping<'a>,
    undoes: &[String],
) -> Result<Proof<'a>> {
    let quoted = object.quoted(session.dialect());
    let statement = format!("DROP SCHEMA {quoted}{}", if is_cascade { " CASCADE" } else { "" });
    if !keeping.keeps() {
        session.execute(&statement).await?;
        return keeping.finish_record(None, undoes);
    }
    let tables = format!(
        "SELECT format('%I.%I', n.nspname, c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = {} AND c.relkind IN ('r', 'p') ORDER BY c.oid",
        text(Engine::Postgres, object.name())
    );
    let tables: Vec<String> = session.rows(&tables).await?.into_iter().flatten().flatten().collect();
    if !tables.is_empty() {
        // Others can still read them, as the copy does.
        session.execute(&format!("LOCK TABLE {} IN EXCLUSIVE MODE", tables.join(", "))).await?;
    }
    let question = definitions(object.name());
    let before = read_definitions(session.rows(&question).await?)?;
    let definition = tools.definition(&object).await?;
    let dropped = DroppedObject { object: object.clone(), hidden_name: None, definition };
    let begun = keeping.object_record(Structure::Dropped(dropped))?.context(said!("Nothing is kept"))?;
    let record = tools.back_up(&object, begun).await?;
    session.execute(&statement).await?;
    // Nobody can put anything into the schema from here on. What others see is how it was until now, so this finds
    // whatever came after the copy was begun. Rolling back leaves it there.
    let seen_by_others = read_definitions(tools.server.run(&question, 1).await?.rows)?;
    if seen_by_others.inside != before.inside {
        bail!(CannotBeKept::because(tr!(
            "%{object} was changed while Swale copied it.",
            object = object.name()
        )));
    }
    let after = read_definitions(session.rows(&question).await?)?;
    if after.outside != before.outside {
        bail!(CannotBeKept::because(tr!(
            "Something outside %{object} depends on it, and would not come back.",
            object = object.name()
        )));
    }
    keeping.finish_record(Some(record), undoes)
}

/// The ids of what this program is dropping now, so nobody gives it back its name in between.
static AT_WORK: Mutex<Option<HashSet<String>>> = Mutex::new(None);

struct AtWork(String);

impl AtWork {
    fn on(id: &str) -> Self {
        Self::ids(|ids| ids.insert(id.to_owned()));
        Self(id.to_owned())
    }

    fn ids<T>(act: impl FnOnce(&mut HashSet<String>) -> T) -> T {
        let mut ids = AT_WORK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        act(ids.get_or_insert_default())
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        Self::ids(|ids| ids.remove(&self.0));
    }
}

async fn hide_and_drop(
    session: &mut impl SqlSession,
    store: &Store,
    object: &Object,
    tools: &Tools<'_>,
    keeping: &Keeping<'_>,
    undoes: &[String],
) -> Result<()> {
    if !keeping.keeps() {
        // The person accepted twice that it does not come back.
        let statement = object.drop_statement(session.dialect());
        return session.execute(&statement).await.map(drop);
    }
    let _at_work = AtWork::on(keeping.id());
    let hidden_name = format!("{HIDDEN}{}", keeping.id());
    let hidden = object.called(&hidden_name);
    let definition = match object {
        Object::Table { .. } => show_create(session, object).await?,
        _ => format!("CREATE DATABASE {}", object.quoted(session.dialect())),
    };
    // From here on a crash is found out by this listing.
    keeping.announce(Renamed { object: object.clone(), hidden_name: hidden_name.clone() })?;
    let rename = object.rename_statement(session.dialect(), &hidden_name);
    if let Err(error) = session.execute(&rename).await {
        return Err(give_back(session, keeping, object, &hidden, error).await);
    }
    let dropped = DroppedObject { object: object.clone(), hidden_name: Some(hidden_name), definition };
    let copied = async {
        let begun = keeping.object_record(Structure::Dropped(dropped))?.context(said!("Nothing is kept"))?;
        let record = tools.back_up(&hidden, begun).await?;
        let proof = keeping.finish_record(Some(record), undoes)?;
        tools.check_backup(store, keeping.id()).await.map_err(not_copied)?;
        Ok(proof)
    };
    let proof = match copied.await {
        Ok(proof) => proof,
        Err(error) => return Err(give_back(session, keeping, object, &hidden, error).await),
    };
    let statement = hidden.drop_statement(session.dialect());
    if let Err(error) = session.execute(&statement).await {
        return Err(give_back(session, keeping, object, &hidden, error).await);
    }
    keeping.is_done(&proof);
    Ok(())
}

/// Puts the old name back after `error`. When even that fails, the listing stays and the next look tries again.
async fn give_back(
    session: &mut impl SqlSession,
    keeping: &Keeping<'_>,
    object: &Object,
    hidden: &Object,
    error: anyhow::Error,
) -> anyhow::Error {
    match has_its_name_back(session, object, hidden).await {
        Ok(true) => {
            keeping.never_happened();
            error
        }
        // It is gone after all, and the copy is complete.
        Ok(false) => error.context(said!("Swale lost the answer of the server. Look at the list of changes")),
        Err(second) => error.context(said!("%{object} is called %{hidden} for now, and gets its name back when the changes are listed again (%{second})", object = object.name(), hidden = hidden.name(), second = format!("{second:#}"))),
    }
}

/// False when it exists under neither name.
async fn has_its_name_back(session: &mut impl SqlSession, object: &Object, hidden: &Object) -> Result<bool> {
    if hidden.exists(session).await? {
        let rename = hidden.rename_statement(session.dialect(), object.name());
        session.execute(&rename).await?;
        return Ok(true);
    }
    object.exists(session).await
}

/// Looks after a drop whose end nobody saw. Returns whether it happened, or None while it may still run.
pub(super) async fn settle(
    session: &mut impl SqlSession,
    entry: &Entry,
    renamed: &Renamed,
    is_complete: bool,
) -> Result<Option<bool>> {
    if AtWork::ids(|ids| ids.contains(&entry.id)) || entry.is_from_other_running_program() {
        return Ok(None);
    }
    let hidden = renamed.object.called(&renamed.hidden_name);
    if hidden.exists(session).await? {
        has_its_name_back(session, &renamed.object, &hidden).await?;
        return Ok(Some(false));
    }
    // Nothing is dropped before its copy is complete.
    Ok(Some(is_complete))
}

async fn show_create(session: &mut impl SqlSession, object: &Object) -> Result<String> {
    let question = format!("SHOW CREATE TABLE {}", object.quoted(session.dialect()));
    let answer = session.rows(&question).await?.pop();
    answer
        .and_then(|row| row.into_iter().nth(1).flatten())
        .context(said!("The server does not describe this table"))
}

/// The name is free, or this fails with `OtherShape`.
pub(super) async fn check_name(session: &mut impl SqlSession, object: &Object) -> Result<()> {
    if object.exists(session).await? {
        bail!(OtherShape(tr!(
            "There is another %{kind} called %{object} now.",
            kind = tr!(object.kind()),
            object = object.name()
        )));
    }
    Ok(())
}

/// What came back has to be there still.
pub(super) async fn check_present(session: &mut impl SqlSession, object: &Object) -> Result<()> {
    if !object.exists(session).await? {
        bail!(OtherShape(tr!("%{object} is gone.", object = object.name())));
    }
    Ok(())
}

pub(super) fn preview(dialect: &impl Dialect, structure: &Structure, new_name: Option<&str>) -> Preview {
    let mut preview = Previewing::default();
    match structure {
        Structure::Dropped(dropped) => {
            preview.add(dropped.definition.clone());
            if let Some(new_name) = new_name {
                preview.add(dropped.object.rename_statement(dialect, new_name));
            }
        }
        Structure::Added(object) => preview.add(object.drop_statement(dialect)),
        _ => {}
    }
    preview.finish()
}

/// One undo of a drop, or of its return.
pub(super) struct Return<'a> {
    pub store: &'a Store,
    pub id: &'a str,
    pub structure: &'a Structure,
    /// For a database whose old name is taken.
    pub new_name: Option<&'a str>,
}

/// Brings the object back, or drops it again.
pub(super) async fn go(
    session: &mut impl SqlSession,
    way: Return<'_>,
    approved: &Preview,
    tools: &Tools<'_>,
    keeping: &Keeping<'_>,
) -> Result<()> {
    let sent = preview(session.dialect(), way.structure, way.new_name);
    ensure!(sent.digest == approved.digest, said!(CHANGED_MEANWHILE));
    let undoes = [way.id.to_owned()];
    let dropped = match way.structure {
        Structure::Dropped(dropped) => dropped,
        Structure::Added(object) => {
            let statement = match object {
                Object::Table { .. } => DropStatement::Table(object.quoted(session.dialect())),
                Object::Schema { name } => DropStatement::Schema { name: name.clone(), is_cascade: true },
                Object::Database { name } => DropStatement::Database(name.clone()),
            };
            return keep_and_drop(session, way.store, &statement, tools, keeping, &undoes).await;
        }
        _ => bail!(said!("This change is not about a whole table or database")),
    };
    let object = way.new_name.map_or_else(|| dropped.object.clone(), |name| dropped.object.called(name));
    check_name(session, &object).await?;
    let hidden = dropped.hidden_name.as_ref().map(|name| dropped.object.called(name));
    if let Some(hidden) = &hidden
        && hidden.exists(session).await?
    {
        let (name, unfinished) = (object.name(), hidden.name());
        bail!(said!(
            "An earlier try left %{unfinished}, an unfinished copy of %{name}. Delete it, then try again",
            unfinished,
            name
        ));
    }
    let record = keeping.object_record(Structure::Added(object.clone()))?;
    let proof = keeping.finish_record(record, &undoes)?;
    let came_back = async {
        tools.restore(way.store, way.id, &object).await.context(said!("It could not come back"))?;
        if let Some(hidden) = &hidden {
            // Only now, when it is complete, others see it under its name.
            let rename = hidden.rename_statement(session.dialect(), object.name());
            session.execute(&rename).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match came_back {
        Ok(()) => {
            keeping.is_done(&proof);
            Ok(())
        }
        Err(error) => {
            if let Some(hidden) = &hidden {
                // It was not there a moment ago, so it is what the program just made, and the record has it all.
                if hidden.exists(session).await.unwrap_or(false) {
                    let statement = hidden.drop_statement(session.dialect());
                    _ = session.execute(&statement).await;
                }
            }
            // Without an answer the next look at the list finds out.
            if matches!(object.exists(session).await, Ok(false)) {
                keeping.never_happened();
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_plain_drop_is_understood() {
        let read = |text| DropStatement::read(Engine::Postgres, text);
        assert_eq!(read("drop table shop.\"Orders\";"), Some(DropStatement::Table("shop.\"Orders\"".into())));
        assert_eq!(read("DROP TABLE a RESTRICT"), Some(DropStatement::Table("a".into())));
        assert_eq!(read("DROP DATABASE Shop"), Some(DropStatement::Database("shop".into())));
        assert_eq!(read("DROP DATABASE \"Shop\""), Some(DropStatement::Database("Shop".into())));
        let schema = |name: &str, is_cascade| Some(DropStatement::Schema { name: name.into(), is_cascade });
        assert_eq!(read("drop schema Shop cascade;"), schema("shop", true));
        assert_eq!(read("DROP SCHEMA \"Shop\""), schema("Shop", false));
        let mysql = DropStatement::read(Engine::MySql, "DROP DATABASE `Shop`");
        assert_eq!(mysql, Some(DropStatement::Database("Shop".into())));
        for text in [
            "DROP TABLE a, b",
            "DROP TABLE a CASCADE",
            "DROP TABLE IF EXISTS a",
            "DROP TABLE a; DROP TABLE b",
            "DROP DATABASE a WITH (FORCE)",
            "DROP DATABASE a.b",
            "DROP DATABASE a CASCADE",
            "DROP SCHEMA a, b",
            "DROP SCHEMA a.b CASCADE",
            "DROP VIEW a",
            "DROP TABLE",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
    }
}
