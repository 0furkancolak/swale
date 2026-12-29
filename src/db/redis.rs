//! Redis. Keys are walked with `SCAN` in small steps, because `KEYS` stops the server for everyone else.

pub mod content;

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write as _,
    future::poll_fn,
    pin::pin,
    sync::atomic::{AtomicBool, Ordering},
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow, bail};
use redis::{
    AsyncConnectionConfig, Client, Cmd, FromRedisValue, IntoConnectionInfo as _, Pipeline, ProtocolVersion,
    RedisError, Value, aio::MultiplexedConnection, cmd, pipe,
};
use tokio::sync::Notify;
use url::Url;

use super::{
    Column, KeyColumn, MAX_CELL_CHARS, Page, Position, QueryResult, Relation, RelationKind, Row, Selection,
    Table, ValueLength,
    details::Facts,
    edit::{self, Access, Change, Changed, ColumnRules, EditRules, NewCell, StoredRow},
};
use crate::settings::page_rows;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// A filter that matches almost nothing gives up its page after this long and goes on with the next one.
const PAGE_TIME: Duration = Duration::from_secs(1);
/// The server answers nobody else during one step. This many keys take it about a millisecond.
const MAX_KEYS_PER_STEP: usize = 5_000;

const KEY: &str = "key";
const KIND: &str = "type";
const TTL: &str = "ttl";
const VALUE: &str = "value";

/// Items that one command reads of a list or another large key.
const ITEMS_PER_STEP: usize = 1_000;
/// A hash with more fields is not opened for editing.
const MAX_EDITED_FIELDS: usize = 10_000;

const PREVIEW_ITEMS: u64 = 10;
/// Per key. A list of ten huge values is not worth the download.
const MAX_PREVIEW_BYTES: u64 = 64 * 1024;
const MAX_CHAR_BYTES: usize = 4;

/// Read-only commands that still do not belong on a connection shared by the whole window. A script can run
/// forever, and stopping it would also stop the scripts of others.
const REFUSED_CATEGORIES: [&str; 3] = ["@blocking", "@connection", "@scripting"];

pub struct Redis {
    /// Opens the short connection that saves changes.
    client: Client,
    connection: MultiplexedConnection,
    database: i64,
    is_closed: AtomicBool,
    cancelled: Notify,
}

impl Redis {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let mut url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
        // The client reads "#insecure" as permission to skip the certificate check.
        url.set_fragment(None);
        let info = url.into_connection_info().map_err(describe)?;
        // The older protocol answers every server version in the same shapes.
        let mut settings = info.redis_settings().clone().set_protocol(ProtocolVersion::RESP2);
        if let Some(password) = password {
            settings = settings.set_password(password);
        }
        let database = settings.db();
        let client = Client::open(info.set_redis_settings(settings)).map_err(describe)?;
        let server = Self::open(client, database).await?;
        // A server that wants a password accepts the connection without one and refuses the first command.
        server.relations().await?;
        Ok(server)
    }

    async fn open(client: Client, database: i64) -> Result<Self> {
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(CONNECT_TIMEOUT))
            .set_response_timeout(Some(ANSWER_TIMEOUT));
        let connection =
            client.get_multiplexed_async_connection_with_config(&config).await.map_err(describe)?;
        Ok(Self { client, connection, database, is_closed: AtomicBool::new(false), cancelled: Notify::new() })
    }

    /// shortcut: a connection that broke while idle is only noticed by the next command, upgrade with a regular
    /// PING when that failed command bothers people.
    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Relaxed)
    }

    pub async fn current_database(&self) -> Result<String> {
        Ok(self.database.to_string())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        let configured: Result<(String, i64)> = self.ask(cmd("CONFIG").arg("GET").arg("databases")).await;
        let numbers = match configured {
            Ok((_, count)) => (0..count).collect(),
            // Hosted servers often refuse CONFIG, so list what is known to exist.
            Err(_) => {
                let keyspace: String = self.ask(cmd("INFO").arg("keyspace")).await?;
                databases_in_use(&keyspace, self.database)
            }
        };
        Ok(numbers.iter().map(i64::to_string).collect())
    }

    pub async fn facts(&self) -> Result<Facts> {
        let info: String = self.ask(&cmd("INFO")).await?;
        Ok(facts_of(&info))
    }

    /// Every server has 16 of them, and most people use one.
    pub async fn empty_databases(&self) -> Result<Vec<String>> {
        let keyspace: String = self.ask(cmd("INFO").arg("keyspace")).await?;
        let in_use = databases_in_use(&keyspace, self.database);
        let is_empty = |name: &String| !in_use.iter().any(|number| number.to_string() == *name);
        Ok(self.databases().await?.into_iter().filter(is_empty).collect())
    }

    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let keys = self.ask(&cmd("DBSIZE")).await?;
        Ok(vec![Relation {
            id: "keys".into(),
            schema: String::new(),
            name: "keys".into(),
            kind: RelationKind::Keys,
            estimated_rows: Some(keys),
        }])
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let column = |name: &str, data_type: &str, is_numeric| Column {
            name: name.into(),
            data_type: data_type.into(),
            is_numeric,
        };
        let columns = vec![
            column(KEY, "string", false),
            column(KIND, "string", false),
            column(TTL, "seconds", true),
            column("size", &tr!("bytes in memory"), true),
            column(VALUE, "preview", false),
        ];
        let key = vec![KeyColumn { name: KEY.into(), data_type: "string".into() }];
        Ok(Table { relation, columns, key })
    }

    /// Holds roughly `PAGE_ROWS` keys, because `SCAN` decides how many it returns. A page can be empty while more
    /// pages follow.
    ///
    /// shortcut: a key can come back on a later page when the server resizes its table meanwhile, upgrade by
    /// remembering the shown keys when people notice doubles.
    pub async fn page(&self, _table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        self.until_cancelled(async {
            let start = match position {
                Position::Start => "0",
                Position::Cursor(cursor) => cursor,
                _ => bail!(said!("Redis pages start from a cursor")),
            };
            let (keys, next) = self.scan(selection.filter.trim(), start).await?;
            let mut rows = self.describe_keys(&keys).await?;
            if selection.value_length == ValueLength::Whole {
                self.fill_in_whole_values(&keys, &mut rows).await?;
            }
            Ok(Page { rows: rows.into_iter().map(|(_, row)| row).collect(), next })
        })
        .await
    }

    /// shortcut: the whole answer is loaded before it is cut, upgrade when people read whole big keys.
    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        self.until_cancelled(async {
            let words = split_command(statement)?;
            self.refuse_unsafe(&words, Allowed::Reading).await?;
            Ok(answer_rows(self.ask(&command_of(&words)).await?, max_rows))
        })
        .await
    }

    /// The answer of the server says what changed, so there is no count next to it.
    pub(in crate::db) async fn run_and_change(&self, statement: &str, max_rows: usize) -> Result<Changed> {
        let words = split_command(statement)?;
        self.refuse_unsafe(&words, Allowed::Changing).await?;
        let result = answer_rows(self.ask(&command_of(&words)).await?, max_rows);
        Ok(Changed { result, affected_rows: None })
    }

    pub async fn access(&self, table: &Table) -> Result<Access> {
        let rules = table.columns.iter().map(|column| match column.name.as_str() {
            TTL => ColumnRules { accepts_null: true, ..ColumnRules::default() },
            VALUE => ColumnRules { is_preview: true, ..ColumnRules::default() },
            KEY => locked(&tr!("Rename a key with RENAME in the query screen.")),
            _ => locked(&tr!("The server works this out from the value.")),
        });
        Ok(Access::Editable(EditRules { columns: rules.collect(), can_add_rows: false }))
    }

    /// A string as it is, and a hash as a JSON object.
    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        let key = key.first().context(said!("The row has no key"))?.as_bytes();
        if table.columns[column].name != VALUE {
            bail!(said!("Only a value can be long here"));
        }
        let kind: String = self.ask(cmd("TYPE").arg(key)).await?;
        let value = match kind.as_str() {
            "none" => bail!(said!("This key is gone, or its name is not plain text")),
            "string" => {
                let bytes: u64 = self.ask(cmd("STRLEN").arg(key)).await?;
                if bytes > (edit::MAX_VALUE_CHARS * MAX_CHAR_BYTES) as u64 {
                    bail!(said!("This value is too long to edit it here"));
                }
                plain_text(self.ask(cmd("GET").arg(key)).await?)?
            }
            "hash" => {
                let count: usize = self.ask(cmd("HLEN").arg(key)).await?;
                if count > MAX_EDITED_FIELDS {
                    bail!(said!(
                        "This hash has more than %{most} fields, too many to edit them here",
                        most = MAX_EDITED_FIELDS
                    ));
                }
                let mut fields = BTreeMap::new();
                for (name, value) in self.pairs_of("HSCAN", key).await? {
                    fields.insert(plain_text(name)?, plain_text(value)?);
                }
                serde_json::to_string_pretty(&fields)?
            }
            other => {
                bail!(said!("A %{other} cannot be edited here. Use its commands in the query screen", other))
            }
        };
        edit::refuse_too_long(Some(&value))?;
        Ok(Some(value))
    }

    /// The server applies all commands or none, and none when a key changed after it was compared.
    pub(in crate::db) async fn save(&self, table: &Table, changes: &[Change]) -> Result<Vec<Option<Row>>> {
        // Watching belongs to a connection, so it cannot be the one that everything else shares.
        let server = Self::open(self.client.clone(), self.database).await?;
        let mut watch = cmd("WATCH");
        let mut transaction = pipe();
        transaction.atomic();
        for change in changes {
            let row = changed_row(change)?;
            watch.arg(row.key.as_slice());
            for words in commands(table, change)? {
                transaction.add_command(command_of(&words));
            }
        }
        let _: () = server.ask(&watch).await?;
        for change in changes {
            server.refuse_changed_key(table, change).await?;
        }
        let applied: Result<Option<Vec<Value>>, RedisError> =
            transaction.query_async(&mut server.connection.clone()).await;
        let applied = applied.map_err(|error| {
            let is_broken = error.is_unrecoverable_error();
            let error = describe(error);
            if is_broken { error.context(edit::OUTCOME_UNKNOWN) } else { error }
        })?;
        if applied.is_none() {
            bail!(said!("A key was changed on the server while saving, so nothing was saved. Try again"));
        }
        let mut stored = Vec::new();
        for change in changes {
            stored.push(match change {
                Change::Update { row, .. } => server.describe_key(&row.key).await?,
                _ => None,
            });
        }
        Ok(stored)
    }

    async fn describe_key(&self, key: &[String]) -> Result<Option<Row>> {
        let key = key.first().context(said!("The row has no key"))?;
        let rows = self.describe_keys(&[key.clone().into_bytes()]).await?;
        Ok(rows.into_iter().next().map(|(_, row)| row))
    }

    async fn refuse_changed_key(&self, table: &Table, change: &Change) -> Result<()> {
        let row = changed_row(change)?;
        let name = edit::name_of(table, change);
        let Some(now) = self.describe_key(&row.key).await? else {
            bail!(said!("%{name} no longer exists on the server, so nothing was saved", name));
        };
        let edited: &[NewCell] = if let Change::Update { cells, .. } = change { cells } else { &[] };
        for (index, column) in table.columns.iter().enumerate() {
            let edited_value =
                edited.iter().find(|cell| cell.column == index).filter(|_| column.name == VALUE);
            let is_same = match (column.name.as_str(), edited_value) {
                (_, Some(cell)) => self.whole_value(table, &row.key, index).await? == cell.original,
                // It counts down by itself.
                (TTL, _) => row.cells[index].is_none() == now[index].is_none(),
                (KEY | KIND | VALUE, _) => row.cells[index] == now[index],
                // The size in memory can change without the value.
                _ => true,
            };
            if !is_same {
                bail!(said!(
                    "%{name} was changed on the server meanwhile, so nothing was saved. See its %{column}",
                    name,
                    column = column.name
                ));
            }
        }
        Ok(())
    }

    /// shortcut: reads one key after the other, upgrade by asking for many at once when exports of small keys over
    /// a slow network take too long.
    async fn fill_in_whole_values(&self, keys: &[Vec<u8>], rows: &mut [(usize, Row)]) -> Result<()> {
        const KIND_CELL: usize = 1;
        const VALUE_CELL: usize = 4;
        const KEY_CELL: usize = 0;
        for (place, row) in rows {
            let key = &keys[*place];
            row[KEY_CELL] = Some(readable(key));
            let kind = row[KIND_CELL].clone().unwrap_or_default();
            row[VALUE_CELL] = self.whole_text(key, &kind).await?;
        }
        Ok(())
    }

    /// The whole value for an export, with everything but a string as JSON. None when the type is not known.
    async fn whole_text(&self, key: &[u8], kind: &str) -> Result<Option<String>> {
        let text = |bytes: &[u8]| serde_json::Value::from(readable(bytes));
        let items: Vec<serde_json::Value> = match kind {
            "string" => {
                let value: Option<Vec<u8>> = self.ask(cmd("GET").arg(key)).await?;
                return Ok(value.map(|value| readable(&value)));
            }
            "hash" => {
                let fields = self.pairs_of("HSCAN", key).await?;
                let fields = fields.iter().map(|(name, value)| (readable(name), text(value)));
                return Ok(Some(serde_json::Value::Object(fields.collect()).to_string()));
            }
            "set" => self.scan_items("SSCAN", key).await?.iter().map(|item| text(item)).collect(),
            "list" => {
                let items: Vec<Vec<u8>> = self.range_of("LRANGE", key, &[]).await?;
                items.iter().map(|item| text(item)).collect()
            }
            "zset" => {
                let members: Vec<(Vec<u8>, String)> = self.range_of("ZRANGE", key, &["WITHSCORES"]).await?;
                let members = members
                    .iter()
                    .map(|(member, score)| serde_json::json!({ "member": text(member), "score": score }));
                members.collect()
            }
            "stream" => {
                let mut entries = Vec::new();
                let mut start = "-".to_owned();
                loop {
                    let mut command = cmd("XRANGE");
                    command.arg(key).arg(&start).arg("+").arg("COUNT").arg(ITEMS_PER_STEP);
                    let found: Vec<(String, Vec<(Vec<u8>, Vec<u8>)>)> = self.ask(&command).await?;
                    let Some((last_id, _)) = found.last() else { break };
                    start = format!("({last_id}");
                    entries.extend(found.iter().map(|(id, fields)| {
                        let fields = fields.iter().map(|(name, value)| [text(name), text(value)]);
                        serde_json::json!({ "id": id, "fields": fields.collect::<Vec<_>>() })
                    }));
                    if found.len() < ITEMS_PER_STEP {
                        break;
                    }
                }
                entries
            }
            _ => return Ok(None),
        };
        Ok(Some(serde_json::Value::Array(items).to_string()))
    }

    /// Everything in a list or a sorted set, in steps that do not hold up the server.
    async fn range_of<T: FromRedisValue>(
        &self,
        command_name: &str,
        key: &[u8],
        options: &[&str],
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        loop {
            let start = items.len();
            let mut command = cmd(command_name);
            command.arg(key).arg(start).arg(start + ITEMS_PER_STEP - 1).arg(options);
            let found: Vec<T> = self.ask(&command).await?;
            let is_last = found.len() < ITEMS_PER_STEP;
            items.extend(found);
            if is_last {
                return Ok(items);
            }
        }
    }

    async fn pairs_of(&self, command_name: &str, key: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let items = self.scan_items(command_name, key).await?;
        let mut items = items.into_iter();
        let mut pairs = Vec::new();
        while let (Some(name), Some(value)) = (items.next(), items.next()) {
            pairs.push((name, value));
        }
        Ok(pairs)
    }

    async fn scan_items(&self, command_name: &str, key: &[u8]) -> Result<Vec<Vec<u8>>> {
        let mut items = Vec::new();
        let mut cursor = "0".to_owned();
        loop {
            let mut command = cmd(command_name);
            command.arg(key).arg(&cursor).arg("COUNT").arg(ITEMS_PER_STEP);
            let (next, found): (String, Vec<Vec<u8>>) = self.ask(&command).await?;
            items.extend(found);
            if next == "0" {
                return Ok(items);
            }
            cursor = next;
        }
    }

    /// A page stops before its next step. Redis cannot stop a single command, so its answer is thrown away.
    pub async fn cancel(&self) -> Result<()> {
        self.cancelled.notify_waiters();
        Ok(())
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

    /// The next keys that match, and where to go on. The same key is listed once.
    async fn scan(&self, pattern: &str, start: &str) -> Result<(Vec<Vec<u8>>, Option<Position>)> {
        let started = Instant::now();
        let mut cursor = start.to_owned();
        let limit = page_rows();
        let mut keys_per_step = limit;
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        loop {
            let mut command = cmd("SCAN");
            command.arg(&cursor);
            if !pattern.is_empty() {
                command.arg("MATCH").arg(pattern);
            }
            command.arg("COUNT").arg(keys_per_step);
            let (next, found): (String, Vec<Vec<u8>>) = self.ask(&command).await?;
            if found.len() < limit / 2 {
                keys_per_step = (keys_per_step * 2).min(MAX_KEYS_PER_STEP);
            }
            keys.extend(found.into_iter().filter(|key| seen.insert(key.clone())));
            if next == "0" {
                return Ok((keys, None));
            }
            if keys.len() >= limit || started.elapsed() > PAGE_TIME {
                return Ok((keys, Some(Position::Cursor(next))));
            }
            cursor = next;
        }
    }

    /// One row per key, with its place in `keys`. A key that expired since it was listed is left out.
    async fn describe_keys(&self, keys: &[Vec<u8>]) -> Result<Vec<(usize, Row)>> {
        let mut questions = pipe();
        for key in keys {
            questions.cmd("TYPE").arg(key).cmd("TTL").arg(key).cmd("MEMORY").arg("USAGE").arg(key);
        }
        let answers = self.ask_each(&questions).await?;
        let facts: Vec<KeyFacts> = keys
            .iter()
            .zip(answers.as_chunks().0)
            .enumerate()
            .filter_map(|(place, (key, [kind, ttl, bytes]))| {
                let kind = read::<String>(kind).unwrap_or_default();
                (kind != "none").then(|| KeyFacts { place, key, kind, ttl: read(ttl), bytes: read(bytes) })
            })
            .collect();
        let values = self.preview_values(&facts).await?;
        let rows = facts.into_iter().zip(values).map(|(facts, value)| {
            let row = vec![
                Some(cell(&readable(facts.key))),
                // Empty when this login may see the key but not read it.
                Some(facts.kind).filter(|kind| !kind.is_empty()),
                // Negative means the key never expires.
                facts.ttl.filter(|seconds| *seconds >= 0).map(|seconds| seconds.to_string()),
                facts.bytes.map(|bytes| bytes.to_string()),
                value.map(|value| cell(&value)),
            ];
            (facts.place, row)
        });
        Ok(rows.collect())
    }

    /// The first part of every value, in the same order. None for types that have no bounded way to read them.
    async fn preview_values(&self, facts: &[KeyFacts<'_>]) -> Result<Vec<Option<String>>> {
        let mut lengths = pipe();
        for KeyFacts { key, kind, .. } in facts {
            match length_command(kind) {
                Some(command) => lengths.cmd(command).arg(key),
                None => lengths.cmd("PING"),
            };
        }
        let lengths: Vec<Option<u64>> = self.ask_each(&lengths).await?.iter().map(read).collect();

        let mut previews = pipe();
        for (facts, length) in facts.iter().zip(&lengths) {
            match length {
                Some(length) if facts.preview_fits(*length) => previews.add_command(preview_command(facts)),
                _ => previews.cmd("PING"),
            };
        }
        let previews = self.ask_each(&previews).await?;

        let values = facts.iter().zip(lengths).zip(previews).map(|((facts, length), preview)| {
            let length = length?;
            if facts.preview_fits(length) {
                preview_text(&facts.kind, length, preview)
            } else {
                Some(tr!("%{length} items, too large to preview", length))
            }
        });
        Ok(values.collect())
    }

    /// Lets through what the server itself calls read-only, or also what it lists as writing.
    async fn refuse_unsafe(&self, words: &[Vec<u8>], allowed: Allowed) -> Result<()> {
        let Some(name) = words.first() else { bail!(said!("Type a command, for example GET user:1")) };
        let shown_name = readable(name).to_uppercase();
        if shown_name == "KEYS" {
            bail!(said!("KEYS stops the server while it reads every key. Filter the key list instead"));
        }
        let mut question = cmd("COMMAND");
        question.arg("INFO").arg(name.as_slice());
        if let Some(subcommand) = words.get(1) {
            question.arg([name.as_slice(), subcommand].join(&b'|'));
        }
        let answers: Vec<Value> = self.ask(&question).await?;
        // "OBJECT" says nothing about "OBJECT ENCODING", so the more precise answer counts.
        let Some(command) = answers.iter().filter_map(CommandInfo::read).next_back() else {
            bail!(said!("The server does not know the command %{shown_name}", shown_name));
        };
        if command.categories.iter().any(|category| REFUSED_CATEGORIES.contains(&category.as_str())) {
            bail!(said!(
                "%{shown_name} was not sent, because it can block the connection or change its state",
                shown_name
            ));
        }
        let has_flag = |wanted: &str| command.flags.iter().any(|flag| flag == wanted);
        if has_flag("readonly") {
            return Ok(());
        }
        match allowed {
            Allowed::Changing if has_flag("write") => Ok(()),
            Allowed::Reading if has_flag("write") => {
                bail!(said!("%{shown_name} was not sent, because it changes data", shown_name))
            }
            _ => bail!(said!(
                "%{shown_name} was not sent, because the server does not list it as read-only",
                shown_name
            )),
        }
    }

    /// For the fixed questions of Swale itself. What a person types goes through `run`, which refuses more.
    pub(crate) async fn ask_text(&self, words: &'static [&'static str]) -> Result<String> {
        let mut command = Cmd::new();
        command.arg(words);
        self.ask(&command).await
    }

    async fn ask<T: FromRedisValue>(&self, command: &Cmd) -> Result<T> {
        // Clones share one connection.
        let answer = command.query_async(&mut self.connection.clone()).await;
        answer.map_err(|error| self.note_failure(error))
    }

    /// An error in one answer does not hide the others.
    async fn ask_each(&self, commands: &Pipeline) -> Result<Vec<Value>> {
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        let mut commands = commands.clone();
        let answers: Result<Vec<Result<Value, RedisError>>, RedisError> =
            commands.ignore_errors().query_async(&mut self.connection.clone()).await;
        let answers = answers.map_err(|error| self.note_failure(error))?;
        // Reading a single key can be forbidden, or its type can change between two questions.
        Ok(answers.into_iter().map(Result::unwrap_or_default).collect())
    }

    fn note_failure(&self, error: RedisError) -> anyhow::Error {
        if error.is_unrecoverable_error() {
            self.is_closed.store(true, Ordering::Relaxed);
        }
        describe(error)
    }
}

#[derive(Clone, Copy)]
enum Allowed {
    Reading,
    Changing,
}

fn command_of(words: &[Vec<u8>]) -> Cmd {
    let mut command = Cmd::new();
    for word in words {
        command.arg(word.as_slice());
    }
    command
}

fn locked(reason: &str) -> ColumnRules {
    ColumnRules { locked: Some(reason.into()), ..ColumnRules::default() }
}

fn changed_row(change: &Change) -> Result<&StoredRow> {
    match change {
        Change::Update { row, .. } | Change::Delete { row } => Ok(row),
        Change::Insert { .. } => bail!(said!("Add a key with SET in the query screen")),
    }
}

/// Editing would write the escaped form back.
fn plain_text(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes)
        .ok()
        .context(said!("This value holds bytes that are not text, so it cannot be edited here"))
}

pub fn statements(table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for change in changes {
        for words in commands(table, change)? {
            let words = words.iter().map(|word| quote_word(&String::from_utf8_lossy(word)));
            lines.push(words.collect::<Vec<_>>().join(" "));
        }
    }
    Ok(lines)
}

/// The words of each command that makes this change.
fn commands(table: &Table, change: &Change) -> Result<Vec<Vec<Vec<u8>>>> {
    let words = |words: &[&str]| words.iter().map(|word| word.as_bytes().to_vec()).collect::<Vec<_>>();
    let row = changed_row(change)?;
    let key = row.key.first().context(said!("The row has no key"))?.as_str();
    let Change::Update { cells, .. } = change else { return Ok(vec![words(&["DEL", key])]) };
    let mut commands = Vec::new();
    for cell in cells {
        match (table.columns[cell.column].name.as_str(), &cell.value) {
            (TTL, None) => commands.push(words(&["PERSIST", key])),
            (TTL, Some(seconds)) => {
                let seconds: u32 =
                    seconds.trim().parse().ok().filter(|seconds| *seconds > 0).with_context(|| {
                        tr!("The ttl of %{key} takes whole seconds from 1 up, or NULL to keep the key", key)
                    })?;
                commands.push(words(&["EXPIRE", key, &seconds.to_string()]));
            }
            (VALUE, Some(value)) => {
                let kind = table.columns.iter().zip(&row.cells).find(|(column, _)| column.name == KIND);
                match kind.and_then(|(_, kind)| kind.as_deref()) {
                    // SET alone would also remove the time to live.
                    Some("string") => commands.push(words(&["SET", key, value, "KEEPTTL"])),
                    Some("hash") => {
                        let before = hash_fields(cell.original.as_deref().unwrap_or("{}"))?;
                        commands.extend(hash_commands(key, &before, &hash_fields(value)?)?);
                    }
                    _ => bail!(said!("Only strings and hashes can be edited here")),
                }
            }
            (name, _) => bail!(said!("The %{name} of %{key} cannot be changed here", name, key)),
        }
    }
    Ok(commands)
}

fn hash_fields(json: &str) -> Result<BTreeMap<String, String>> {
    serde_json::from_str(json).context(
        said!("Write a hash as a JSON object with every value in quotes, such as {\"name\": \"Ada\", \"age\": \"36\"}"),
    )
}

/// Only touches the fields that differ.
fn hash_commands(
    key: &str,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Result<Vec<Vec<Vec<u8>>>> {
    if after.is_empty() {
        bail!(said!("Redis has no empty hashes. Delete the key %{key} instead", key));
    }
    let bytes = |word: &str| word.as_bytes().to_vec();
    let changed = after.iter().filter(|(name, value)| before.get(*name) != Some(*value));
    let changed: Vec<_> = changed.flat_map(|(name, value)| [bytes(name), bytes(value)]).collect();
    let removed: Vec<_> =
        before.keys().filter(|name| !after.contains_key(*name)).map(|name| bytes(name)).collect();
    let mut commands = Vec::new();
    for (command, words) in [("HSET", changed), ("HDEL", removed)] {
        if !words.is_empty() {
            commands.push([vec![bytes(command), bytes(key)], words].concat());
        }
    }
    Ok(commands)
}

/// The way `split_command` reads it back.
fn quote_word(word: &str) -> String {
    let is_plain = |character: char| character.is_alphanumeric() || "_-.:/@".contains(character);
    if !word.is_empty() && word.chars().all(is_plain) {
        return word.to_owned();
    }
    let escaped = word.replace('\\', "\\\\").replace('"', "\\\"");
    let escaped = escaped.replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
    format!("\"{escaped}\"")
}

struct KeyFacts<'a> {
    place: usize,
    key: &'a [u8],
    kind: String,
    ttl: Option<i64>,
    bytes: Option<u64>,
}

impl KeyFacts<'_> {
    /// shortcut: the server measures a few items and this takes them for typical, upgrade by asking for the length
    /// of each item when a mixed key makes a page slow.
    fn preview_fits(&self, length: u64) -> bool {
        if self.kind == "string" {
            return true;
        }
        let Some(bytes) = self.bytes else { return false };
        let bytes_per_item = bytes / length.max(1);
        bytes_per_item * length.min(PREVIEW_ITEMS) <= MAX_PREVIEW_BYTES
    }
}

fn length_command(kind: &str) -> Option<&'static str> {
    match kind {
        "string" => Some("STRLEN"),
        "list" => Some("LLEN"),
        "set" => Some("SCARD"),
        "hash" => Some("HLEN"),
        "zset" => Some("ZCARD"),
        "stream" => Some("XLEN"),
        _ => None,
    }
}

/// Only for the types that `length_command` knows.
fn preview_command(KeyFacts { key, kind, .. }: &KeyFacts) -> Cmd {
    let last_item = PREVIEW_ITEMS - 1;
    let mut command = Cmd::new();
    match kind.as_str() {
        "list" => command.arg("LRANGE").arg(key).arg(0).arg(last_item),
        "set" => command.arg("SSCAN").arg(key).arg(0).arg("COUNT").arg(PREVIEW_ITEMS),
        "hash" => command.arg("HSCAN").arg(key).arg(0).arg("COUNT").arg(PREVIEW_ITEMS),
        "zset" => command.arg("ZRANGE").arg(key).arg(0).arg(last_item).arg("WITHSCORES"),
        "stream" => command.arg("XRANGE").arg(key).arg("-").arg("+").arg("COUNT").arg(PREVIEW_ITEMS),
        _ => command.arg("GETRANGE").arg(key).arg(0).arg((MAX_CELL_CHARS + 1) * MAX_CHAR_BYTES - 1),
    };
    command
}

fn preview_text(kind: &str, length: u64, answer: Value) -> Option<String> {
    let mut items = match (kind, answer) {
        ("string", Value::BulkString(bytes)) => return Some(readable(&bytes)),
        ("list", Value::Array(items)) => texts(&items),
        ("set", scanned) => texts(&scanned_items(scanned)?),
        ("hash", scanned) => pairs(&scanned_items(scanned)?),
        ("zset", Value::Array(items)) => pairs(&items),
        ("stream", Value::Array(entries)) => entries.iter().filter_map(stream_entry).collect(),
        _ => return None,
    };
    if (items.len() as u64) < length {
        items.push("…".into());
    }
    Some(items.join(", "))
}

/// `SSCAN` and `HSCAN` answer with a cursor and the items.
fn scanned_items(answer: Value) -> Option<Vec<Value>> {
    let (_cursor, items): (Value, Vec<Value>) = redis::from_redis_value(answer).ok()?;
    Some(items)
}

fn texts(items: &[Value]) -> Vec<String> {
    items.iter().map(|item| value_text(item).unwrap_or_default()).collect()
}

fn pairs(items: &[Value]) -> Vec<String> {
    texts(items).as_chunks().0.iter().map(|[name, value]| format!("{name}: {value}")).collect()
}

fn stream_entry(entry: &Value) -> Option<String> {
    let (id, fields): (String, Vec<Value>) = read(entry)?;
    Some(format!("{id} {{{}}}", pairs(&fields).join(", ")))
}

struct CommandInfo {
    flags: Vec<String>,
    /// Empty before Redis 6.
    categories: Vec<String>,
}

impl CommandInfo {
    /// The server describes a command by position. None when it does not know the command.
    fn read(answer: &Value) -> Option<Self> {
        const FLAGS: usize = 2;
        const CATEGORIES: usize = 6;
        let Value::Array(details) = answer else { return None };
        Some(Self {
            flags: read(details.get(FLAGS)?)?,
            categories: details.get(CATEGORIES).and_then(read).unwrap_or_default(),
        })
    }
}

fn answer_rows(answer: Value, max_rows: usize) -> QueryResult {
    let items = match answer {
        Value::Array(items) => items,
        single => vec![single],
    };
    QueryResult {
        columns: vec![Column { name: "value".into(), data_type: String::new(), is_numeric: false }],
        is_cut: items.len() > max_rows,
        rows: items.iter().take(max_rows).map(|item| vec![value_text(item)]).collect(),
    }
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::Nil => None,
        Value::BulkString(bytes) => Some(readable(bytes)),
        Value::Array(items) => Some(format!("[{}]", texts(items).join(", "))),
        Value::Okay => Some("OK".into()),
        Value::ServerError(error) => Some(error.to_string()),
        other => read(other),
    }
}

fn read<T: FromRedisValue>(value: &Value) -> Option<T> {
    match value {
        Value::Nil => None,
        value => redis::from_redis_value_ref(value).ok(),
    }
}

/// Text stays as it is, and bytes that are not text become `\x` codes like in redis-cli.
fn readable(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        text += chunk.valid();
        for byte in chunk.invalid() {
            // Writing to a string cannot fail.
            let _ = write!(text, "\\x{byte:02x}");
        }
    }
    text
}

fn cell(text: &str) -> String {
    text.chars().take(MAX_CELL_CHARS + 1).collect()
}

/// From lines like `db3:keys=1,expires=0`. The first database always exists.
fn databases_in_use(keyspace: &str, current: i64) -> Vec<i64> {
    let named = keyspace.lines().filter_map(|line| line.strip_prefix("db")?.split_once(':')?.0.parse().ok());
    let mut numbers: Vec<i64> = named.chain([0, current]).collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

/// The servers that grew out of Redis name the version of Redis they behave like, and their own.
fn facts_of(info: &str) -> Facts {
    let value_of = |name: &str| info.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'));
    let version = ["valkey_version", "dragonfly_version", "redis_version"].into_iter().find_map(value_of);
    let version = version.map(|version| version.trim().trim_start_matches("df-v").to_owned());
    let bytes = value_of("used_memory").and_then(|bytes| bytes.trim().parse().ok());
    Facts { version, bytes, product: None }
}

/// Splits a command line the way redis-cli does: `SET "two words" 'it\'s' "\x00"`.
fn split_command(line: &str) -> Result<Vec<Vec<u8>>> {
    let mut words = Vec::new();
    let mut rest = line.trim_start();
    while let Some(first) = rest.chars().next() {
        let (word, after) = match first {
            '"' | '\'' => quoted_word(&rest[1..], first)?,
            _ => {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                (rest.as_bytes()[..end].to_vec(), &rest[end..])
            }
        };
        if after.starts_with(|next: char| !next.is_whitespace()) {
            bail!(said!("Put a space after the closing quote"));
        }
        words.push(word);
        rest = after.trim_start();
    }
    Ok(words)
}

/// Reads up to the closing quote and also returns what follows it.
fn quoted_word(text: &str, quote: char) -> Result<(Vec<u8>, &str)> {
    let mut word = Vec::new();
    let mut chars = text.chars();
    while let Some(next) = chars.next() {
        if next == quote {
            return Ok((word, chars.as_str()));
        }
        if next != '\\' {
            word.extend(next.encode_utf8(&mut [0; MAX_CHAR_BYTES]).bytes());
            continue;
        }
        let escaped = chars.next().context(said!("The command ends inside quotes"))?;
        if quote == '\'' {
            // Single quotes only escape themselves.
            if escaped != '\'' {
                word.push(b'\\');
            }
            word.extend(escaped.encode_utf8(&mut [0; MAX_CHAR_BYTES]).bytes());
            continue;
        }
        match escaped {
            'n' => word.push(b'\n'),
            'r' => word.push(b'\r'),
            't' => word.push(b'\t'),
            'x' => {
                let code = chars.as_str().get(..2).and_then(|digits| u8::from_str_radix(digits, 16).ok());
                word.push(code.context(said!("Write two hexadecimal digits after \\x"))?);
                chars = chars.as_str()[2..].chars();
            }
            other => word.extend(other.encode_utf8(&mut [0; MAX_CHAR_BYTES]).bytes()),
        }
    }
    bail!(said!("The command ends inside quotes"))
}

/// Says what the server said, without the client's own words around it.
fn describe(error: RedisError) -> anyhow::Error {
    match (error.code(), error.detail()) {
        (Some("ERR"), Some(detail)) => anyhow!("{detail}"),
        (Some(code), Some(detail)) => anyhow!("{code} {detail}"),
        _ => anyhow!("{error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_quoted_words_like_redis_cli() {
        let words = split_command(r#"  GET "two words\n" 'it\'s \d' "\x00\xffğ" "" plain "#).unwrap();
        let expected: [&[u8]; 6] = [b"GET", b"two words\n", br"it's \d", b"\x00\xff\xc4\x9f", b"", b"plain"];
        assert_eq!(words, expected);
        for broken in [r#"GET "open"#, r#"GET "a"b"#, r#"GET "\xg1""#, r#"GET "\xğ""#, r#"GET "a\"#] {
            assert!(split_command(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn a_shown_command_reads_back_as_the_same_words() {
        for word in ["user:1", "", "two words", r#"say "hi" \ 'x'"#, "a\nb\tc\r", "ğ{}"] {
            assert_eq!(split_command(&quote_word(word)).unwrap(), [word.as_bytes()], "{word}");
        }
    }

    #[test]
    fn a_hash_edit_only_sends_the_fields_that_differ() {
        let before = hash_fields(r#"{"a": "1", "b": "2", "c": "3"}"#).unwrap();
        let after = hash_fields(r#"{"a": "1", "b": "5", "d": "4"}"#).unwrap();
        let commands = hash_commands("h", &before, &after).unwrap();
        let commands: Vec<String> =
            commands.iter().map(|words| String::from_utf8(words.join(&b' ')).unwrap()).collect();
        assert_eq!(commands, ["HSET h b 5 d 4", "HDEL h c"]);
        assert!(hash_commands("h", &before, &BTreeMap::new()).is_err());
        assert!(hash_fields(r#"{"a": 1}"#).is_err());
    }

    #[test]
    fn a_server_names_its_own_version() {
        let info = "# Server\r\nredis_version:7.2.4\r\nvalkey_version:8.0.1\r\nused_memory:1024\r\n";
        let expected = Facts { version: Some("8.0.1".into()), bytes: Some(1024), product: None };
        assert_eq!(facts_of(info), expected);
    }

    #[test]
    fn lists_databases_without_config() {
        let keyspace = "# Keyspace\r\ndb10:keys=1,expires=0\r\ndb2:keys=5,expires=1\r\n";
        assert_eq!(databases_in_use(keyspace, 7), [0, 2, 7, 10]);
    }

    #[test]
    fn a_key_with_huge_items_gets_no_preview() {
        let key = |bytes| KeyFacts { place: 0, key: b"k", kind: "list".into(), ttl: None, bytes };
        assert!(key(Some(500_000_000)).preview_fits(10_000_000));
        assert!(!key(Some(500_000_000)).preview_fits(1));
        assert!(!key(None).preview_fits(1));
    }
}
