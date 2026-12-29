//! Cassandra and ScyllaDB. Neither has read-only sessions, so only statements that read are
//! sent, except in `run_and_change`.

use anyhow::{Context as _, Result, bail};
use tokio::sync::Notify;
use url::Url;

use super::{
    Column, Engine, KeyColumn, Page, Position, QueryResult, Relation, RelationKind, Row, Selection, Table,
    cql::{Address, Connection, Consistency, Rows, hex},
    edit::Changed,
    http_json::{AnswerTooLarge, Login, percent_decode},
    sql::quote_identifier,
};
use crate::{guard, settings::page_rows};

/// The most rows the server prepares at once for a typed query.
const MAX_ROWS_PER_ANSWER: usize = 1000;
const NUMERIC_TYPES: [&str; 9] =
    ["tinyint", "smallint", "int", "bigint", "varint", "counter", "decimal", "float", "double"];

pub struct Cassandra {
    connection: Connection,
    /// From the URL. Empty lists every keyspace.
    keyspace: String,
    cancelled: Notify,
}

impl Cassandra {
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
        let address = Address {
            host: url.host_str().context(said!("The URL has no host"))?.trim_matches(['[', ']']),
            port: url.port().unwrap_or(Engine::Cassandra.default_port()),
            uses_tls: url.query_pairs().any(|(name, value)| name == "secure" && value == "true"),
        };
        let connection = Connection::open(address, Login::user_and_password(&url, password)).await?;
        let keyspace = percent_decode(url.path().trim_matches('/'));
        if !keyspace.is_empty() {
            connection.query(&format!("USE {}", quote_identifier(&keyspace)), 1, None).await?;
        }
        Ok(Self { connection, keyspace, cancelled: Notify::new() })
    }

    pub fn is_closed(&self) -> bool {
        self.connection.is_closed()
    }

    pub async fn current_database(&self) -> Result<String> {
        Ok(self.keyspace.clone())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        let rows = self.all_rows("SELECT keyspace_name FROM system_schema.keyspaces").await?;
        let names = rows.into_iter().map(|row| texts(row).map(|[name]| name)).collect::<Result<Vec<_>>>()?;
        let mut names: Vec<String> = names.into_iter().filter(|name| !is_system(name)).collect();
        names.sort();
        Ok(names)
    }

    /// The server only knows how many partitions one node has, so there is no row count.
    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let mut relations = Vec::new();
        for (list, name_column, kind) in [
            ("tables", "table_name", RelationKind::Table),
            ("views", "view_name", RelationKind::MaterializedView),
        ] {
            let statement = format!("SELECT keyspace_name, {name_column} FROM system_schema.{list}");
            for row in self.all_rows(&statement).await? {
                let [schema, name] = texts(row)?;
                let is_shown =
                    if self.keyspace.is_empty() { !is_system(&schema) } else { schema == self.keyspace };
                if is_shown {
                    let id = format!("{schema}.{name}");
                    relations.push(Relation { id, schema, name, kind, estimated_rows: None });
                }
            }
        }
        relations.sort_by(|one, other| (&one.schema, &one.name).cmp(&(&other.schema, &other.name)));
        Ok(relations)
    }

    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let statement = format!(
            "SELECT column_name, type, kind, position FROM system_schema.columns
             WHERE keyspace_name = {} AND table_name = {}",
            quote_text(&relation.schema),
            quote_text(&relation.name)
        );
        let mut columns = Vec::new();
        for row in self.all_rows(&statement).await? {
            let [name, data_type, kind, position] = texts(row)?;
            let place = match kind.as_str() {
                "partition_key" => Place::Partition(position.parse()?),
                "clustering" => Place::Clustering(position.parse()?),
                _ => Place::Value,
            };
            columns.push((place, name, data_type));
        }
        if columns.is_empty() {
            bail!(said!(
                "%{schema}.%{relation} no longer exists",
                schema = relation.schema,
                relation = relation.name
            ));
        }
        columns.sort();
        let key = columns.iter().filter(|(place, ..)| *place != Place::Value);
        let key =
            key.map(|(_, name, data_type)| KeyColumn { name: name.clone(), data_type: data_type.clone() });
        let key = key.collect();
        let columns = columns.into_iter().map(|(_, name, data_type)| Column {
            is_numeric: NUMERIC_TYPES.contains(&data_type.as_str()),
            name,
            data_type,
        });
        Ok(Table { relation, columns: columns.collect(), key })
    }

    /// The filter ends the statement, so a person can add ALLOW FILTERING when the server asks for it.
    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let paging_state = match position {
            Position::Start => None,
            Position::Cursor(state) => Some(from_hex(state).context(said!("This page no longer exists"))?),
            _ => bail!(said!("Pages of a table start from a cursor")),
        };
        let statement = page_statement(table, selection);
        let mut max_rows = page_rows();
        let found = loop {
            // The server cannot shorten values, so large rows come in smaller pages.
            match self.query(Consistency::OneReplica, &statement, max_rows, paging_state.as_deref()).await {
                Err(error) if error.is::<AnswerTooLarge>() && max_rows > 1 => {
                    max_rows = max_rows.div_ceil(10)
                }
                answer => break answer?,
            }
        };
        let shorten = |text| selection.value_length.cut(text);
        let shorten_row = |row: Row| row.into_iter().map(|cell| cell.map(shorten)).collect();
        Ok(Page {
            rows: found.rows.into_iter().map(shorten_row).collect(),
            next: found.paging_state.map(|state| Position::Cursor(hex(&state))),
        })
    }

    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        guard::refuse_writes(Engine::Cassandra, statement)?;
        self.run_with(Consistency::OneReplica, statement, max_rows).await
    }

    /// Sends what a person approved. Nothing can take it back.
    pub(in crate::db) async fn run_and_change(&self, statement: &str, max_rows: usize) -> Result<Changed> {
        let result = self.run_with(Consistency::MostReplicas, statement, max_rows).await?;
        Ok(Changed { result, affected_rows: None })
    }

    async fn run_with(
        &self,
        consistency: Consistency,
        statement: &str,
        max_rows: usize,
    ) -> Result<QueryResult> {
        let mut result = QueryResult::default();
        let mut paging_state = None;
        loop {
            // One row more than wanted tells whether there are others.
            let missing = max_rows + 1 - result.rows.len();
            let found = self
                .query(consistency, statement, missing.min(MAX_ROWS_PER_ANSWER), paging_state.as_deref())
                .await?;
            result.columns = found
                .columns
                .iter()
                .map(|column| Column {
                    name: column.name.clone(),
                    data_type: String::new(),
                    is_numeric: column.is_numeric(),
                })
                .collect();
            result.rows.extend(found.rows);
            paging_state = found.paging_state;
            if paging_state.is_none() || result.rows.len() > max_rows {
                break;
            }
        }
        result.is_cut = result.rows.len() > max_rows;
        result.rows.truncate(max_rows);
        Ok(result)
    }

    /// Stops waiting. CQL cannot stop a query, the server ends it with its own time limit.
    pub async fn cancel(&self) -> Result<()> {
        self.cancelled.notify_waiters();
        Ok(())
    }

    async fn query(
        &self,
        consistency: Consistency,
        statement: &str,
        page_rows: usize,
        paging_state: Option<&[u8]>,
    ) -> Result<Rows> {
        tokio::select! {
            answer = self.connection.query_with(consistency, statement, page_rows, paging_state) => answer,
            () = self.cancelled.notified() => bail!(said!("Cancelled")),
        }
    }

    /// For the server's own short lists.
    async fn all_rows(&self, statement: &str) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        let mut paging_state = None;
        loop {
            let found =
                self.connection.query(statement, MAX_ROWS_PER_ANSWER, paging_state.as_deref()).await?;
            rows.extend(found.rows);
            paging_state = found.paging_state;
            if paging_state.is_none() {
                return Ok(rows);
            }
        }
    }
}

/// Where a column stands in its table: the partition key, then the clustering key, then the rest.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Partition(u16),
    Clustering(u16),
    Value,
}

fn page_statement(table: &Table, selection: &Selection) -> String {
    let columns: Vec<String> = table.columns.iter().map(|column| quote_identifier(&column.name)).collect();
    let schema = quote_identifier(&table.relation.schema);
    let name = quote_identifier(&table.relation.name);
    let mut statement = format!("SELECT {} FROM {schema}.{name}", columns.join(", "));
    if !selection.filter.trim().is_empty() {
        statement += &format!(" WHERE {}", selection.filter);
    }
    statement
}

fn is_system(keyspace: &str) -> bool {
    keyspace == "system" || keyspace.starts_with("system_")
}

/// CQL has no backslash escapes.
fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn texts<const COUNT: usize>(row: Row) -> Result<[String; COUNT]> {
    let texts: Option<Vec<String>> = row.into_iter().collect();
    let texts = texts.and_then(|texts| texts.try_into().ok());
    texts.context(said!("The server left out a value it always sends"))
}

fn from_hex(digits: &str) -> Option<Vec<u8>> {
    digits.as_bytes().chunks(2).map(|pair| u8::from_str_radix(str::from_utf8(pair).ok()?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paging_state_survives_as_text() {
        assert_eq!(from_hex(&hex(&[0, 15, 255])), Some(vec![0, 15, 255]));
        assert_eq!(from_hex("0g"), None);
        assert_eq!(from_hex("ğ"), None);
    }
}
