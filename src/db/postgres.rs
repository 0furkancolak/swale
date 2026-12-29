//! PostgreSQL over the simple query protocol, which returns every type as text and also works through
//! connection poolers that do not keep prepared statements.

mod bound;
pub mod pooler;

use std::{
    error::Error as _,
    net::{IpAddr, Ipv4Addr},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use native_tls::TlsConnector;
use postgres_native_tls::MakeTlsConnector;
use tokio_postgres::{
    CancelToken, Client, Config, SimpleQueryMessage, SimpleQueryRow, config::SslMode, error::SqlState,
};
use url::Url;

use crate::undo::{self, Keeping, Proof};

use super::{
    Column, Engine, KeyColumn, Opening, Page, Position, QueryResult, Relation, RelationKind, Row, Selection,
    Table,
    edit::{
        self, Access, Applied, Change, Changed, ColumnRules, Dialect, EditRules, Exact, ExactSettings,
        SqlSession,
    },
    script,
    sql::{quote_identifier, quote_literal},
};
use crate::{
    certificates,
    secrets::IsTunnelled,
    session_settings,
    settings::{page_rows, time_limit_seconds},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Every server is made with it.
const USUAL_DATABASE: &str = "postgres";

/// Goes with each text that reads, and holds only for it. A setting for the whole session would be wrong behind a
/// pooler: the next text can reach another connection, and the setting would stay on one that other programs use.
/// Without synchronized scans, reading by offset starts at the same row every time.
fn reading() -> String {
    let seconds = time_limit_seconds();
    format!(
        "SET LOCAL transaction_read_only = on;
         SET LOCAL statement_timeout = '{seconds}s';
         SET LOCAL synchronize_seqscans = off;"
    )
}

const READING_STATEMENTS: usize = 3;
/// For servers that ignore the ones above, such as CockroachDB.
fn reading_for_session() -> String {
    let seconds = time_limit_seconds();
    format!(
        "SET default_transaction_read_only = on;
         SET statement_timeout = '{seconds}s';
         SET synchronize_seqscans = off"
    )
}

/// A row that someone else is changing must not hold up saving forever.
fn saving() -> String {
    let seconds = time_limit_seconds();
    format!("BEGIN READ WRITE; SET LOCAL statement_timeout = '{seconds}s'; SET LOCAL lock_timeout = '10s'")
}

/// How the server writes values, whatever the person set. The parts that decide how it reads them stay. Copying many
/// old rows may take longer than a statement of the person, and the size of a record is its limit.
const EXACT_SETTINGS: ExactSettings = ExactSettings {
    set: "SELECT set_config('swale.' || lower(name), current_setting(name), true),
                 set_config(name, value, true)
          FROM (VALUES ('DateStyle', 'ISO'), ('IntervalStyle', 'postgres'), ('TimeZone', 'UTC'),
                       ('extra_float_digits', '3'), ('bytea_output', 'hex'), ('lc_monetary', 'C'),
                       ('statement_timeout', '0')) AS s(name, value)",
    put_back: "SELECT set_config(name, current_setting('swale.' || lower(name)), true)
          FROM (VALUES ('DateStyle'), ('IntervalStyle'), ('TimeZone'), ('extra_float_digits'), ('bytea_output'),
                       ('lc_monetary'), ('statement_timeout')) AS s(name)",
};

pub struct Postgres {
    client: Client,
    /// For the short connections that carry a cancel request or a change.
    config: Config,
    tls: MakeTlsConnector,
    /// Stops the typed statement that is changing data.
    changing: Mutex<Option<CancelToken>>,
    is_pooler_console: bool,
}

impl Postgres {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        Self::connect_with(url, &Opening { password, is_tunnelled: IsTunnelled::No, settings: &[] }).await
    }

    pub async fn connect_with(url: &str, opening: &Opening<'_>) -> Result<Self> {
        let (mut config, certificates) = connection_config(url, opening.password)?;
        if opening.is_tunnelled == IsTunnelled::Yes {
            // The host is only the name in the certificate then. This address is never read from the URL: whoever
            // can write an option there would receive the password.
            config.hostaddr(IpAddr::V4(Ipv4Addr::LOCALHOST));
        }
        if !opening.settings.is_empty() {
            let from_url = config.get_options().unwrap_or_default();
            let settings = session_settings::as_postgres_options(opening.settings);
            config.options(format!("{from_url} {settings}").trim().to_owned());
        }
        let tls = MakeTlsConnector::new(tls_connector(config.get_ssl_mode(), &certificates)?);
        let client = match open(&config, &tls).await {
            // Without a name the server takes the database named after the user, which need not exist.
            Err(error)
                if config.get_dbname().is_none() && error.code() == Some(&SqlState::UNDEFINED_DATABASE) =>
            {
                config.dbname(USUAL_DATABASE);
                open(&config, &tls).await
            }
            opened => opened,
        };
        let client = client.map_err(describe)?;
        let is_pooler_console =
            config.get_dbname() == Some(pooler::DATABASE) && pooler::is_console(&client).await;
        if is_pooler_console {
            return Ok(Self { client, config, tls, changing: Mutex::default(), is_pooler_console });
        }
        let answer = only_rows(read(&client, "SHOW transaction_read_only").await?);
        if answer.first().and_then(|row| row.get(0)) != Some("on") {
            client.batch_execute(&reading_for_session()).await.map_err(describe)?;
        }
        Ok(Self { client, config, tls, changing: Mutex::default(), is_pooler_console })
    }

    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }

    pub async fn current_database(&self) -> Result<String> {
        if self.is_pooler_console {
            return Ok(pooler::DATABASE.into());
        }
        let rows = self.rows("SELECT current_database()").await?;
        text(rows.first().context(said!("The server did not name the database"))?, 0)
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        if self.is_pooler_console {
            return Ok(Vec::new());
        }
        let rows = self
            .rows(
                "SELECT datname FROM pg_database
                 WHERE datallowconn AND NOT datistemplate AND has_database_privilege(oid, 'CONNECT')
                   AND NOT (datname = 'system' AND version() LIKE 'CockroachDB%')
                 ORDER BY datname",
            )
            .await?;
        rows.iter().map(|row| text(row, 0)).collect()
    }

    pub async fn relations(&self) -> Result<Vec<Relation>> {
        if self.is_pooler_console {
            return Ok(Vec::new());
        }
        let rows = self
            .rows(
                // The rows of a TimescaleDB hypertable are in its chunks.
                "SELECT c.oid, n.nspname, c.relname, c.relkind, coalesce(chunks.row_count, c.reltuples)::bigint
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                 LEFT JOIN (
                     SELECT inhparent, sum(chunk.reltuples) FILTER (WHERE chunk.reltuples >= 0) AS row_count
                     FROM pg_inherits
                     JOIN pg_class chunk ON chunk.oid = inhrelid
                     JOIN pg_namespace place ON place.oid = chunk.relnamespace
                     WHERE place.nspname ~ '^_timescaledb_'
                     GROUP BY inhparent
                 ) AS chunks ON chunks.inhparent = c.oid
                 WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
                   AND n.nspname NOT IN ('information_schema', 'crdb_internal') AND n.nspname !~ '^(pg_|_?timescaledb_)'
                 ORDER BY n.nspname, c.relname",
            )
            .await?;
        let mut relations: Vec<Relation> = rows.iter().map(read_relation).collect::<Result<_>>()?;
        // Only CockroachDB answers this, and PostgreSQL is not asked.
        let has_no_counts = !rows.is_empty() && rows.iter().all(|row| row.get(4).is_none());
        if has_no_counts
            && let Ok(counts) = self
                .rows("SELECT schema_name, table_name, estimated_row_count FROM [SHOW TABLES] WHERE type = 'table'")
                .await
        {
            for relation in &mut relations {
                let is_it = |row: &&SimpleQueryRow| {
                    row.get(0) == Some(&relation.schema) && row.get(1) == Some(&relation.name)
                };
                let count = counts.iter().find(is_it).and_then(|row| row.get(2));
                relation.estimated_rows = count.and_then(|count| count.parse().ok());
            }
        }
        Ok(relations)
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let oid = quote_literal(&relation.id);
        let columns = self
            .rows(&format!(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod), t.typcategory = 'N'
                 FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid
                 WHERE a.attrelid = {oid}::oid AND a.attnum > 0 AND NOT a.attisdropped
                 ORDER BY a.attnum"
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
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod)
                 FROM pg_index i
                 CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, place)
                 JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                 WHERE i.indrelid = {oid}::oid AND i.indisprimary AND k.place <= i.indnkeyatts
                 ORDER BY k.place"
            ))
            .await?;
        let key = key.iter().map(read_key_column).collect::<Result<Vec<_>>>()?;
        Ok(Table { relation, columns, key })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let limit = page_rows();
        let rows = self.rows(&page_statement(table, selection, position, limit)).await?;
        let next = if rows.len() < limit { None } else { next_position(table, selection, position, &rows)? };
        let rows = rows.iter().map(|row| read_cells(row, table.columns.len())).collect();
        Ok(Page { rows, next })
    }

    /// shortcut: the client buffers the whole answer before it is cut, upgrade by streaming when the SQL editor
    /// runs statements without a limit on large tables.
    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        if script::lifts_protection(statement, Engine::Postgres) {
            bail!(said!("This would switch off the protection against changes"));
        }
        let messages = if self.is_pooler_console {
            self.client.simple_query(statement).await.map_err(describe)?
        } else {
            read(&self.client, statement).await?
        };
        Ok(read_answer(messages, statement, max_rows).result)
    }

    /// Runs on a connection of its own, so nothing else can write by accident meanwhile. There is no time limit,
    /// because `cancel` stops it.
    pub(in crate::db) async fn run_and_change(
        &self,
        statement: &str,
        expected_rows: Option<u64>,
        max_rows: usize,
    ) -> Result<Changed> {
        if self.is_pooler_console {
            bail!(said!("Swale only reads what PgBouncer says about itself"));
        }
        let client = open(&self.config, &self.tls).await.map_err(describe)?;
        if expected_rows.is_some() {
            client.batch_execute("BEGIN READ WRITE").await.map_err(describe)?;
        }
        self.set_changing(Some(client.cancel_token()));
        let answer = client.simple_query(statement).await.map_err(describe);
        self.set_changing(None);
        let answer = read_answer(answer?, statement, max_rows);
        if let Some(expected) = expected_rows {
            if answer.affected_rows != Some(expected) {
                // Closing the connection would undo it as well.
                client.batch_execute("ROLLBACK").await.map_err(describe)?;
                bail!(edit::other_row_count(expected, answer.affected_rows, true));
            }
            client.batch_execute("COMMIT").await.map_err(describe)?;
        }
        // Only inside an open transaction does the clock of `now()` stand still.
        let is_open = rows(&client, "SELECT now() <> statement_timestamp()").await?;
        if is_open.first().is_some_and(|row| row.get(0) == Some("t")) {
            bail!(said!(
                "Nothing was changed, because the transaction was not finished. Add COMMIT at the end"
            ));
        }
        Ok(answer)
    }

    pub async fn cancel(&self) -> Result<()> {
        let changing = self.changing.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some(changing) = changing {
            changing.cancel_query(self.tls.clone()).await.map_err(describe)?;
        }
        self.client.cancel_token().cancel_query(self.tls.clone()).await.map_err(describe)
    }

    fn set_changing(&self, token: Option<CancelToken>) {
        *self.changing.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = token;
    }

    pub async fn access(&self, table: &Table) -> Result<Access> {
        let kind = match table.relation.kind {
            RelationKind::Table => None,
            RelationKind::ForeignTable => Some(tr!("a table of another server")),
            _ => Some(tr!("a view")),
        };
        if let Some(kind) = kind {
            return Ok(Access::ReadOnly(tr!(
                "This is %{kind}. Its rows are changed where they are stored.",
                kind
            )));
        }
        if table.key.is_empty() {
            return Ok(Access::ReadOnly(tr!(
                "This table has no primary key, so nothing names a single row. Add one to edit it."
            )));
        }
        let replica = self.rows("SELECT pg_is_in_recovery()").await?;
        if replica.first().is_some_and(|row| row.get(0) == Some("t")) {
            return Ok(Access::ReadOnly(tr!(
                "This server is a replica, which only the main server changes."
            )));
        }
        // Old servers lack some of these columns, and as JSON they are simply missing.
        let rows = self
            .rows(&format!(
                "SELECT a.attname, NOT a.attnotnull, a.atthasdef,
                        coalesce(to_jsonb(a)->>'attgenerated', ''), coalesce(to_jsonb(a)->>'attidentity', ''),
                        (SELECT json_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_enum e
                         WHERE e.enumtypid = a.atttypid)
                 FROM pg_attribute a WHERE a.attrelid = {}::oid AND a.attnum > 0 AND NOT a.attisdropped",
                quote_literal(&table.relation.id)
            ))
            .await?;
        let rules = table.columns.iter().map(|column| {
            let row = rows.iter().find(|row| row.get(0) == Some(&column.name));
            read_rules(
                column,
                row.with_context(|| said!("The column %{column} no longer exists", column = column.name))?,
            )
        });
        Ok(Access::Editable(EditRules { columns: rules.collect::<Result<_>>()?, can_add_rows: true }))
    }

    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        let rows = self.rows(&edit::whole_value_statement(&PostgresSql, table, key, column)?).await?;
        edit::read_whole_value(rows.iter().map(|row| read_cells(row, 1)).collect())
    }

    /// A connection of its own to the same database, for administration and moving data. It may write.
    pub(crate) async fn open_session(&self) -> Result<Client> {
        open(&self.config, &self.tls).await.map_err(describe)
    }

    /// For the tools of PostgreSQL, which log in themselves.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// A connection of its own for one approved change.
    pub(in crate::db) async fn changing_session(&self) -> Result<Saving> {
        let client = open(&self.config, &self.tls).await.map_err(describe)?;
        Ok(Saving { client })
    }

    /// Runs a simple UPDATE or DELETE and keeps the old rows. `cancel` stops it.
    pub(in crate::db) async fn run_and_keep(
        &self,
        statement: &str,
        expected_rows: Option<u64>,
        keeping: Keeping<'_>,
    ) -> Result<Option<u64>> {
        let mut session = self.changing_session().await?;
        self.set_changing(Some(session.client.cancel_token()));
        let changed = undo::keeping::run_statement(&mut session, statement, expected_rows, keeping).await;
        self.set_changing(None);
        changed
    }

    pub(in crate::db) async fn save(
        &self,
        table: &Table,
        changes: &[Change],
        keeping: Keeping<'_>,
    ) -> Result<Vec<Option<Row>>> {
        edit::save_rows(&mut self.changing_session().await?, table, changes, keeping).await
    }

    async fn rows(&self, statement: &str) -> Result<Vec<SimpleQueryRow>> {
        Ok(only_rows(read(&self.client, statement).await?))
    }
}

async fn open(config: &Config, tls: &MakeTlsConnector) -> Result<Client, tokio_postgres::Error> {
    let (client, connection) = config.connect(tls.clone()).await?;
    // Its error also reaches whoever waits for a query, so there is nothing to report here.
    tokio::spawn(connection);
    Ok(client)
}

/// Runs a text that only reads. The server treats one message as one transaction, so an error or the end of the text
/// also ends the settings.
async fn read(client: &Client, statement: &str) -> Result<Vec<SimpleQueryMessage>> {
    let mut messages = client.simple_query(&format!("{}{statement}", reading())).await.map_err(describe)?;
    let mut settings_left = READING_STATEMENTS;
    messages.retain(|message| {
        let is_setting = settings_left > 0;
        if is_setting && matches!(message, SimpleQueryMessage::CommandComplete(_)) {
            settings_left -= 1;
        }
        !is_setting
    });
    Ok(messages)
}

/// Runs a text in whatever transaction is open.
async fn rows(client: &Client, statement: &str) -> Result<Vec<SimpleQueryRow>> {
    Ok(only_rows(client.simple_query(statement).await.map_err(describe)?))
}

fn only_rows(messages: Vec<SimpleQueryMessage>) -> Vec<SimpleQueryRow> {
    let rows = messages.into_iter().filter_map(|message| match message {
        SimpleQueryMessage::Row(row) => Some(row),
        _ => None,
    });
    rows.collect()
}

/// Keeps the rows of the last statement that returned any, and adds up the changed rows of all of them.
fn read_answer(messages: Vec<SimpleQueryMessage>, script: &str, max_rows: usize) -> Changed {
    let statements = script::statements(script, Engine::Postgres);
    let mut statements = statements.iter();
    let mut answer = Changed::default();
    let mut returned_rows = false;
    for message in messages {
        match message {
            SimpleQueryMessage::RowDescription(columns) => {
                let columns = columns.iter().map(|column| Column {
                    name: column.name().to_owned(),
                    data_type: String::new(),
                    is_numeric: false,
                });
                answer.result = QueryResult { columns: columns.collect(), ..QueryResult::default() };
                returned_rows = true;
            }
            SimpleQueryMessage::Row(row) if answer.result.rows.len() < max_rows => {
                answer.result.rows.push(read_cells(&row, row.len()));
            }
            SimpleQueryMessage::Row(_) => answer.result.is_cut = true,
            SimpleQueryMessage::CommandComplete(count) => {
                let statement = statements.next();
                if statement.is_some_and(|words| script::counts_changed_rows(words, returned_rows)) {
                    answer.affected_rows = Some(answer.affected_rows.unwrap_or(0) + count);
                }
                returned_rows = false;
            }
            _ => {}
        }
    }
    answer
}

pub fn statements(table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    edit::statements(&PostgresSql, table, changes)
}

struct PostgresSql;

impl Dialect for PostgresSql {
    fn engine(&self) -> Engine {
        Engine::Postgres
    }

    /// Every type can read the text that it writes.
    fn exact(&self, _: &str) -> Option<Exact> {
        Some(Exact::Text)
    }

    fn exact_cell(&self, column: &str, _: Exact) -> String {
        format!("t.{}::text", quote_identifier(column))
    }

    fn exact_size(&self, column: &str, _: Exact) -> String {
        format!("octet_length(t.{}::text)", quote_identifier(column))
    }

    fn exact_literal(&self, _: Exact, value: &str) -> Result<String> {
        Ok(quote_literal(value))
    }

    fn exact_key(&self, data_type: &str, _: Exact, value: &str) -> Result<String> {
        Ok(format!("{}::{data_type}", quote_literal(value)))
    }

    fn exact_settings(&self) -> Option<ExactSettings> {
        Some(EXACT_SETTINGS)
    }

    fn identifier(&self, name: &str) -> String {
        quote_identifier(name)
    }

    /// Without a type, so the server takes the text as input for the column and refuses what does not fit. A cast
    /// would cut it silently.
    fn literal(&self, _: &Column, value: &str) -> Result<String> {
        Ok(quote_literal(value))
    }

    fn key_literal(&self, column: &KeyColumn, value: &str) -> Result<String> {
        Ok(format!("{}::{}", quote_literal(value), column.data_type))
    }

    fn cell(&self, column: &Column, max_chars: Option<usize>) -> String {
        let text = format!("t.{}::text", quote_identifier(&column.name));
        match max_chars {
            Some(max_chars) => format!("left({text}, {max_chars})"),
            None => text,
        }
    }

    fn default_row(&self) -> &'static str {
        "DEFAULT VALUES"
    }
}

/// The connection that saves one set of changes.
pub(in crate::db) struct Saving {
    client: Client,
}

impl SqlSession for Saving {
    fn dialect(&self) -> &impl Dialect {
        &PostgresSql
    }

    async fn begin(&mut self) -> Result<()> {
        self.client.batch_execute(&saving()).await.map_err(describe)
    }

    async fn begin_reading(&mut self) -> Result<()> {
        self.client.batch_execute("BEGIN READ ONLY").await.map_err(describe)
    }

    async fn commit(&mut self, _: &Proof<'_>) -> Result<()> {
        self.client.batch_execute("COMMIT").await.map_err(|error| {
            let is_answer = error.as_db_error().is_some();
            let error = describe(error);
            if is_answer { error } else { error.context(edit::OUTCOME_UNKNOWN) }
        })
    }

    async fn rollback(&mut self) -> Result<()> {
        self.client.batch_execute("ROLLBACK").await.map_err(describe)
    }

    async fn rows(&mut self, statement: &str) -> Result<Vec<Row>> {
        let rows = rows(&self.client, statement).await?;
        Ok(rows.iter().map(|row| read_cells(row, row.len())).collect())
    }

    async fn execute(&mut self, statement: &str) -> Result<u64> {
        let messages = self.client.simple_query(statement).await.map_err(describe)?;
        let counts = messages.iter().filter_map(|message| match message {
            SimpleQueryMessage::CommandComplete(count) => Some(*count),
            _ => None,
        });
        Ok(counts.sum())
    }

    async fn apply(&mut self, table: &Table, change: &Change, statement: &str) -> Result<Applied> {
        let key = table.key.iter().map(|column| format!("{}::text", quote_identifier(&column.name)));
        let returning = match change {
            Change::Delete { .. } => String::new(),
            _ => format!(" RETURNING {}", key.collect::<Vec<_>>().join(", ")),
        };
        let messages =
            self.client.simple_query(&format!("{statement}{returning}")).await.map_err(describe)?;
        let mut applied = Applied { affected_rows: 0, key: None };
        for message in messages {
            match message {
                SimpleQueryMessage::Row(row) => {
                    applied.key = read_cells(&row, row.len()).into_iter().collect()
                }
                SimpleQueryMessage::CommandComplete(count) => applied.affected_rows = count,
                _ => {}
            }
        }
        Ok(applied)
    }
}

fn read_rules(column: &Column, row: &SimpleQueryRow) -> Result<ColumnRules> {
    let is_generated = !text(row, 3)?.is_empty();
    let identity = text(row, 4)?;
    let locked = match identity.as_str() {
        _ if is_generated => Some(tr!("The server calculates this column.")),
        "a" => Some(tr!("The server numbers this column itself.")),
        _ => None,
    };
    let choices = match row.get(5) {
        Some(labels) => serde_json::from_str(labels)
            .context(said!("The server listed the values of a type unreadably"))?,
        None if column.data_type == "boolean" => vec!["true".to_owned(), "false".to_owned()],
        None => Vec::new(),
    };
    Ok(ColumnRules {
        choices,
        locked,
        accepts_null: text(row, 1)? == "t",
        has_default: text(row, 2)? == "t" || is_generated || !identity.is_empty(),
        is_preview: false,
    })
}

fn connection_config(url: &str, password: Option<&str>) -> Result<(Config, certificates::Files)> {
    let mut url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
    // The client only knows "require", and it always verifies the certificate then.
    let mut certificates = certificates::Files::default();
    let options: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, value)| !certificates.take(name, value))
        .map(|(name, value)| match (name.as_ref(), value.as_ref()) {
            ("sslmode", "verify-ca" | "verify-full") => (name.into_owned(), "require".into()),
            _ => (name.into_owned(), value.into_owned()),
        })
        .collect();
    url.set_query(None);
    if url.set_scheme("postgres").is_err() {
        bail!(said!("This is not a valid connection URL"));
    }
    if !options.is_empty() {
        url.query_pairs_mut().extend_pairs(options);
        // The client does not read a plus as a space.
        let query = url.query().unwrap_or_default().replace('+', "%20");
        url.set_query(Some(&query));
    }
    let mut config: Config = url.as_str().parse().map_err(describe)?;
    if let Some(password) = password {
        config.password(password);
    }
    config.application_name("Swale").connect_timeout(CONNECT_TIMEOUT);
    Ok((config, certificates))
}

fn tls_connector(mode: SslMode, certificates: &certificates::Files) -> Result<TlsConnector> {
    // "prefer" may continue without TLS at all, so refusing a certificate would not protect anything.
    let accept_any_certificate = mode == SslMode::Prefer;
    let mut tls = TlsConnector::builder();
    tls.danger_accept_invalid_certs(accept_any_certificate)
        .danger_accept_invalid_hostnames(accept_any_certificate);
    certificates.add_to(&mut tls)?;
    tls.build().context(said!("TLS is not available"))
}

/// Says what the server said, or the innermost cause when it never answered.
pub(crate) fn describe(error: tokio_postgres::Error) -> anyhow::Error {
    if let Some(answer) = error.as_db_error() {
        return anyhow!("{}", answer.message());
    }
    match error.source() {
        Some(cause) => anyhow!("{error}: {cause}"),
        None => anyhow!("{error}"),
    }
}

/// Selects every column cut to the cell limit, then the whole key values, which the next page starts from.
fn page_statement(table: &Table, selection: &Selection, position: &Position, limit: usize) -> String {
    let max_chars = selection.value_length.max_chars();
    let cells = table.columns.iter().map(|column| PostgresSql.cell(column, max_chars));
    let key_names: Vec<String> =
        table.key.iter().map(|column| format!("t.{}", quote_identifier(&column.name))).collect();
    let key_values = key_names.iter().map(|name| format!("{name}::text"));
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
        let last: Vec<String> = table
            .key
            .iter()
            .zip(last)
            .map(|(column, value)| format!("{}::{}", quote_literal(value), column.data_type))
            .collect();
        conditions.push(format!("({}) > ({})", key_names.join(", "), last.join(", ")));
    }
    if !conditions.is_empty() {
        statement += &format!(" WHERE {}", conditions.join(" AND "));
    }
    let sorted_column = selection.sort.as_ref().map(|sort| {
        let direction = if sort.descending { "DESC" } else { "ASC" };
        format!("t.{} {direction} NULLS LAST", quote_identifier(&sort.column))
    });
    // The key keeps rows with the same value in the same order on every page.
    let order: Vec<String> = sorted_column.into_iter().chain(key_names).collect();
    if !order.is_empty() {
        statement += &format!(" ORDER BY {}", order.join(", "));
    }
    statement += &format!(" LIMIT {limit}");
    if let Position::Offset(skipped) = position {
        statement += &format!(" OFFSET {skipped}");
    }
    statement
}

fn next_position(
    table: &Table,
    selection: &Selection,
    current: &Position,
    rows: &[SimpleQueryRow],
) -> Result<Option<Position>> {
    let Some(last_row) = rows.last() else { return Ok(None) };
    if table.key.is_empty() || selection.sort.is_some() {
        let skipped = if let Position::Offset(skipped) = current { *skipped } else { 0 };
        return Ok(Some(Position::Offset(skipped + rows.len())));
    }
    let first_key_index = table.columns.len();
    let key = (0..table.key.len()).map(|nth| text(last_row, first_key_index + nth)).collect::<Result<_>>()?;
    Ok(Some(Position::AfterKey(key)))
}

fn read_cells(row: &SimpleQueryRow, count: usize) -> Vec<Option<String>> {
    (0..count).map(|index| row.get(index).map(str::to_owned)).collect()
}

fn read_relation(row: &SimpleQueryRow) -> Result<Relation> {
    let kind = match text(row, 3)?.as_str() {
        "v" => RelationKind::View,
        "m" => RelationKind::MaterializedView,
        "f" => RelationKind::ForeignTable,
        _ => RelationKind::Table,
    };
    // -1 means never counted, a view always says 0, and CockroachDB leaves it out.
    let estimated_rows =
        row.get(4).and_then(|count| count.parse().ok()).filter(|_| kind != RelationKind::View);
    Ok(Relation { id: text(row, 0)?, schema: text(row, 1)?, name: text(row, 2)?, kind, estimated_rows })
}

fn read_column(row: &SimpleQueryRow) -> Result<Column> {
    Ok(Column { name: text(row, 0)?, data_type: text(row, 1)?, is_numeric: text(row, 2)? == "t" })
}

fn read_key_column(row: &SimpleQueryRow) -> Result<KeyColumn> {
    Ok(KeyColumn { name: text(row, 0)?, data_type: text(row, 1)? })
}

fn text(row: &SimpleQueryRow, index: usize) -> Result<String> {
    row.get(index).map(str::to_owned).context(said!("The server left out a value it always sends"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_cannot_swallow_the_rest_of_the_statement() {
        let relation = Relation {
            id: "1".into(),
            schema: "public".into(),
            name: "orders".into(),
            kind: RelationKind::Table,
            estimated_rows: None,
        };
        let table = Table {
            relation,
            columns: vec![],
            key: vec![KeyColumn { name: "id".into(), data_type: "int".into() }],
        };
        let selection = Selection { filter: "a OR b -- note".into(), ..Selection::default() };
        let statement = page_statement(&table, &selection, &Position::AfterKey(vec!["7".into()]), 200);
        assert!(
            statement.contains("WHERE (a OR b -- note\n) AND (t.\"id\") > ('7'::int) ORDER BY"),
            "{statement}"
        );
    }

    #[test]
    fn verified_tls_modes_become_require() {
        let (config, _) =
            connection_config("postgres://me@db.example/shop?sslmode=verify-full", Some("p@ss")).unwrap();
        assert_eq!(config.get_ssl_mode(), SslMode::Require);
        assert_eq!(config.get_password(), Some("p@ss".as_bytes()));
        assert_eq!(config.get_dbname(), Some("shop"));
    }
}
