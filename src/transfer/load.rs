//! Writes many rows into one table in one transaction. The transaction stays open until the person keeps or
//! undoes it, and every row the server refused is known by its line.

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use bytes::Bytes;
use futures_util::{SinkExt as _, pin_mut};
use mysql_async::prelude::Queryable as _;

use super::Record;
use crate::{
    admin::{names, session::Session},
    db::{Engine, Server, mysql, postgres},
    guard::{Approval, Approved},
};

/// More than this means that the columns are matched wrongly, not that single rows are bad.
pub const MAX_REFUSED: usize = 1_000;
/// The same when nothing at all was accepted.
const REFUSED_FROM_THE_START: usize = 100;
/// How long the server waits for the decision before it undoes everything by itself.
pub const DECIDE_WITHIN_MINUTES: u32 = 10;

/// Rows go to the server in pieces of about this size.
pub const BATCH_BYTES: usize = 1024 * 1024;
pub const BATCH_ROWS: usize = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetColumn {
    pub name: String,
    pub data_type: String,
}

/// Where the rows go. The values of a record are in the order of `columns`.
#[derive(Clone, Debug)]
pub struct Target {
    pub schema: String,
    pub table: String,
    pub columns: Vec<TargetColumn>,
    /// Makes the table first. It has to be new.
    pub is_new: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub line: u64,
    pub reason: String,
}

impl Target {
    /// What a person approves, and what `Load::begin` checks.
    pub fn statements(&self, engine: Engine) -> Result<Vec<String>> {
        ensure!(!self.table.trim().is_empty(), said!("Give the table a name"));
        ensure!(!self.columns.is_empty(), said!("Choose at least one column"));
        let mut statements = Vec::new();
        if self.is_new {
            let columns: Vec<String> = self
                .columns
                .iter()
                .map(|column| format!("    {} {}", names::identifier(engine, &column.name), column.data_type))
                .collect();
            statements.push(format!("CREATE TABLE {} (\n{}\n)", self.name(engine), columns.join(",\n")));
        }
        statements.push(match engine {
            Engine::Postgres => {
                format!("COPY {} ({}) FROM STDIN", self.name(engine), self.column_names(engine))
            }
            Engine::MySql => self.insert(),
            other => bail!(said!("Swale cannot import into %{other} yet", other = other.label())),
        });
        Ok(statements)
    }

    fn insert(&self) -> String {
        let places = vec!["?"; self.columns.len()].join(", ");
        format!("{} ({places})", self.insert_start())
    }

    fn insert_start(&self) -> String {
        let engine = Engine::MySql;
        format!("INSERT INTO {} ({}) VALUES", self.name(engine), self.column_names(engine))
    }

    fn name(&self, engine: Engine) -> String {
        names::qualified(engine, &self.schema, &self.table)
    }

    fn column_names(&self, engine: Engine) -> String {
        let names: Vec<String> =
            self.columns.iter().map(|column| names::identifier(engine, &column.name)).collect();
        names.join(", ")
    }
}

/// An open transaction with the rows in it. Dropping it closes the connection, which undoes everything except a
/// new MySQL table.
pub struct Load {
    session: Session,
    engine: Engine,
    target: Target,
    /// Noted in the list of changes when the person decides.
    approved: Approved,
    pub accepted: u64,
    pub refused: Vec<Refused>,
}

/// Why a piece was not written.
enum Failure {
    /// The rows are to blame, so a smaller piece may work.
    Rows {
        reason: String,
        /// The place of the row in the piece, when the server named one.
        place: Option<usize>,
    },
    /// The connection, the rights or the server. Nothing more can be written.
    Everything(anyhow::Error),
}

impl Load {
    pub async fn begin(server: &Server, approval: Approval, target: Target) -> Result<Self> {
        let engine = server.engine();
        let statements = target.statements(engine)?;
        let approved = approval.redeem(server)?;
        approved.covers(&statements)?;
        approved.loss_accepted()?;
        let mut session = Session::open(server).await?;
        let limit = DECIDE_WITHIN_MINUTES * 60;
        match engine {
            Engine::Postgres => {
                let setup = format!("SET idle_in_transaction_session_timeout = '{limit}s'");
                session.execute(&setup).await?;
                session.begin().await?;
                if target.is_new {
                    session.execute(&statements[0]).await?;
                }
            }
            _ => {
                if !target.is_new {
                    refuse_without_transactions(&mut session, &target).await?;
                }
                session.execute(&format!("SET SESSION wait_timeout = {limit}, time_zone = '+00:00'")).await?;
                // MySQL ends the transaction before it makes a table, so this cannot be part of it.
                if target.is_new {
                    session.execute(&statements[0]).await?;
                }
                session.begin().await?;
            }
        }
        Ok(Self { session, engine, target, approved, accepted: 0, refused: Vec::new() })
    }

    /// Fails when nothing more can be written. Refused rows are not a failure until there are too many.
    pub async fn write(&mut self, records: &[Record]) -> Result<()> {
        let expected = self.target.columns.len();
        let mut fitting = Vec::new();
        for record in records {
            if record.values.len() == expected {
                fitting.push(record);
            } else {
                let reason = tr!(
                    "It has %{count} values instead of %{expected}",
                    count = record.values.len(),
                    expected
                );
                self.refuse(record.line, reason)?;
            }
        }
        // Splits a piece that fails until the rows to blame are alone. A row that the server names is also tried
        // alone, because a trigger can make it name another one.
        let mut waiting = vec![fitting.as_slice()];
        while let Some(piece) = waiting.pop() {
            if piece.is_empty() {
                continue;
            }
            match self.write_piece(piece).await {
                Ok(()) => self.accepted += piece.len() as u64,
                Err(Failure::Everything(error)) => return Err(error),
                Err(Failure::Rows { reason, place }) => {
                    if let [record] = piece {
                        self.refuse(record.line, reason)?;
                    } else if let Some(place) = place.filter(|place| *place < piece.len()) {
                        let (before, rest) = piece.split_at(place);
                        let (named, after) = rest.split_at(1);
                        waiting.extend([after, named, before]);
                    } else {
                        let (first, second) = piece.split_at(piece.len() / 2);
                        waiting.extend([second, first]);
                    }
                }
            }
        }
        Ok(())
    }

    /// For a row that could not even be read.
    pub fn refuse(&mut self, line: u64, reason: String) -> Result<()> {
        self.refused.push(Refused { line, reason });
        let first = &self.refused[0];
        let example = tr!("Line %{line}: %{reason}", line = first.line, reason = first.reason);
        if self.accepted == 0 && self.refused.len() >= REFUSED_FROM_THE_START {
            bail!(said!(
                "The first %{first} rows were all refused, so nothing was kept. %{example}",
                first = REFUSED_FROM_THE_START,
                example
            ));
        }
        if self.refused.len() > MAX_REFUSED {
            bail!(said!(
                "More than %{most} rows were refused, so nothing was kept. %{example}",
                most = MAX_REFUSED,
                example
            ));
        }
        Ok(())
    }

    async fn write_piece(&mut self, piece: &[&Record]) -> Result<(), Failure> {
        match &mut self.session {
            Session::Postgres(client) => {
                let mut text = String::new();
                for record in piece {
                    write_copy_line(&mut text, record, &self.target.columns);
                }
                let statement = format!(
                    "COPY {} ({}) FROM STDIN",
                    self.target.name(Engine::Postgres),
                    self.target.column_names(Engine::Postgres)
                );
                let whole = |error| Failure::Everything(postgres::describe(error));
                client.batch_execute("SAVEPOINT piece").await.map_err(whole)?;
                let copied = async {
                    let sink = client.copy_in::<_, Bytes>(&statement).await?;
                    pin_mut!(sink);
                    sink.send(Bytes::from(text)).await?;
                    sink.finish().await
                };
                match copied.await {
                    Ok(_) => client.batch_execute("RELEASE piece").await.map_err(whole),
                    Err(error) => {
                        // Data exceptions, broken constraints and what a trigger raises.
                        let code = error.code().map(|code| code.code().to_owned()).unwrap_or_default();
                        let blames_rows = ["22", "23", "P0"].iter().any(|class| code.starts_with(class));
                        if !blames_rows {
                            return Err(whole(error));
                        }
                        let undo = "ROLLBACK TO piece; RELEASE piece";
                        client.batch_execute(undo).await.map_err(whole)?;
                        // "COPY orders, line 3, column id"
                        let place =
                            error.as_db_error().and_then(|answer| number_after(answer.where_()?, ", line "));
                        Err(Failure::Rows { reason: postgres::describe(error).to_string(), place })
                    }
                }
            }
            Session::MySql(connection) => {
                let mut statement = self.target.insert_start();
                for (index, record) in piece.iter().enumerate() {
                    statement.push_str(if index == 0 { " (" } else { ", (" });
                    for (index, (column, value)) in self.target.columns.iter().zip(&record.values).enumerate()
                    {
                        if index > 0 {
                            statement.push_str(", ");
                        }
                        match value {
                            None => statement.push_str("NULL"),
                            Some(value) => statement.push_str(&mysql_value(&column.data_type, value)),
                        }
                    }
                    statement.push(')');
                }
                connection.query_drop(statement).await.map_err(|error| {
                    // The numbers that MySQL and MariaDB give to values that do not fit, missing values, broken
                    // constraints and what a trigger raises.
                    const ABOUT_ROWS: [u16; 21] = [
                        1048, 1062, 1136, 1216, 1264, 1265, 1292, 1300, 1364, 1366, 1367, 1406, 1411, 1416,
                        1452, 1644, 1690, 3140, 3156, 3819, 4025,
                    ];
                    match &error {
                        mysql_async::Error::Server(answer) if ABOUT_ROWS.contains(&answer.code) => {
                            let place = number_after(&answer.message, " at row ");
                            Failure::Rows { reason: answer.message.to_string(), place }
                        }
                        _ => Failure::Everything(mysql::describe(error)),
                    }
                })
            }
        }
    }

    /// The final confirmation.
    pub async fn keep(mut self) -> Result<u64> {
        let kept = self.session.commit().await;
        self.approved.finish(&kept, Some(self.accepted));
        kept.map(|()| self.accepted)
    }

    pub async fn undo(mut self) -> Result<()> {
        self.session.rollback().await?;
        if self.engine == Engine::MySql && self.target.is_new {
            // Made by `begin` a moment ago, with a statement that fails when the table exists.
            let name = self.target.name(self.engine);
            let dropped = self.session.execute(&format!("DROP TABLE {name}")).await;
            dropped.with_context(|| {
                said!("The rows are gone, but the new table %{name} is still there", name)
            })?;
        }
        Ok(())
    }
}

/// Rows in such a table could not be taken back.
async fn refuse_without_transactions(session: &mut Session, target: &Target) -> Result<()> {
    let literal = |value| names::literal(Engine::MySql, value);
    let rows = session
        .rows(&format!(
            "SELECT e.TRANSACTIONS, t.ENGINE FROM information_schema.TABLES t
             JOIN information_schema.ENGINES e ON e.ENGINE = t.ENGINE
             WHERE t.TABLE_SCHEMA = {} AND t.TABLE_NAME = {}",
            literal(&target.schema),
            literal(&target.table)
        ))
        .await?;
    let row = rows
        .first()
        .ok_or_else(|| anyhow!(said!("%{table} is not a table that takes rows", table = target.table)))?;
    if row.first().cloned().flatten().as_deref() != Some("YES") {
        let engine = row.get(1).cloned().flatten().unwrap_or_default();
        bail!(said!(
            "%{table} is a %{engine} table, which cannot take an import back. Nothing was changed",
            table = target.table,
            engine
        ));
    }
    Ok(())
}

/// The place, counted from 0, that a message names, counted from 1.
fn number_after(text: &str, words: &str) -> Option<usize> {
    let (_, rest) = text.rsplit_once(words)?;
    let digits = rest.split(|character: char| !character.is_ascii_digit()).next()?;
    digits.parse::<usize>().ok()?.checked_sub(1)
}

/// PostgreSQL's text format for COPY.
fn write_copy_line(output: &mut String, record: &Record, columns: &[TargetColumn]) {
    for (index, (value, column)) in record.values.iter().zip(columns).enumerate() {
        if index > 0 {
            output.push('\t');
        }
        let Some(value) = value else {
            output.push_str("\\N");
            continue;
        };
        if column.data_type.eq_ignore_ascii_case("bytea")
            && let Some(hex) = hex_digits(value)
        {
            output.push_str("\\\\x");
            output.push_str(hex);
            continue;
        }
        for character in value.chars() {
            match character {
                '\\' => output.push_str("\\\\"),
                '\t' => output.push_str("\\t"),
                '\n' => output.push_str("\\n"),
                '\r' => output.push_str("\\r"),
                other => output.push(other),
            }
        }
    }
    output.push('\n');
}

/// Bytes, the way Swale or PostgreSQL writes them.
fn hex_digits(value: &str) -> Option<&str> {
    let digits = value.strip_prefix("\\x").or_else(|| value.strip_prefix("0x"))?;
    let is_hex = digits.len() % 2 == 0 && digits.bytes().all(|byte| byte.is_ascii_hexdigit());
    is_hex.then_some(digits)
}

/// MySQL has no word for true in a value, and does not know `Z`.
fn mysql_value(data_type: &str, value: &str) -> String {
    let data_type = data_type.to_ascii_lowercase();
    let is = |names: &[&str]| names.iter().any(|name| data_type.starts_with(name));
    if is(&["tinyint", "bool", "bit"]) {
        // PostgreSQL writes t and f.
        if ["true", "t"].iter().any(|word| value.eq_ignore_ascii_case(word)) {
            return "1".into();
        }
        if ["false", "f"].iter().any(|word| value.eq_ignore_ascii_case(word)) {
            return "0".into();
        }
        if is(&["bit"]) && value.bytes().all(|byte| byte.is_ascii_digit()) {
            return value.to_owned();
        }
    }
    if is(&["datetime", "timestamp"])
        && let Some(local) = value.strip_suffix(['Z', 'z'])
    {
        return mysql::quote_literal(&format!("{local}+00:00"));
    }
    if is(&["datetime", "timestamp"])
        && let Some(short_offset) = value.len().checked_sub(3)
        && value.is_char_boundary(short_offset)
        && value.len() > 16
        && value[short_offset..].starts_with(['+', '-'])
    {
        // PostgreSQL writes +03 where MySQL wants +03:00.
        return mysql::quote_literal(&format!("{value}:00"));
    }
    let is_binary = is(&["binary", "varbinary", "tinyblob", "blob", "mediumblob", "longblob"]);
    if is_binary && let Some(hex) = hex_digits(value) {
        return format!("X'{hex}'");
    }
    mysql::quote_literal(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_lines_keep_every_character() {
        let values = vec![Some("a\tb\\\r\nc".to_owned()), None, Some("0x00ff".into()), Some("0x00ff".into())];
        let types = ["text", "text", "text", "bytea"];
        let columns = types.map(|name| TargetColumn { name: "c".into(), data_type: name.into() });
        let mut line = String::new();
        write_copy_line(&mut line, &Record { line: 1, values }, &columns);
        assert_eq!(line, "a\\tb\\\\\\r\\nc\t\\N\t0x00ff\t\\\\x00ff\n");
    }

    #[test]
    fn finds_the_row_that_the_server_names() {
        assert_eq!(number_after("COPY t, line 3, column a: \"x\"", ", line "), Some(2));
        assert_eq!(
            number_after("Incorrect integer value: 'at row 9' for column 'a' at row 12", " at row "),
            Some(11)
        );
        assert_eq!(number_after("Duplicate entry '1'", " at row "), None);
    }

    #[test]
    fn mysql_gets_values_in_its_own_spelling() {
        assert_eq!(mysql_value("tinyint(1)", "TRUE"), "1");
        assert_eq!(mysql_value("tinyint(1)", "f"), "0");
        assert_eq!(mysql_value("varchar(9)", "true"), "'true'");
        assert_eq!(mysql_value("datetime(6)", "2026-12-25T10:00:00Z"), "'2026-12-25T10:00:00+00:00'");
        assert_eq!(mysql_value("datetime", "2026-12-25 10:00:00+03"), "'2026-12-25 10:00:00+03:00'");
        assert_eq!(mysql_value("datetime", "2026-12-25"), "'2026-12-25'");
        assert_eq!(mysql_value("longblob", "\\x00ff"), "X'00ff'");
        assert_eq!(mysql_value("text", "it's \\"), "'it''s \\\\'");
    }
}
