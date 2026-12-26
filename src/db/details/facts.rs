//! What the first page of a connection says about a database. Everything here comes from the server's own
//! statistics: no request reads a table, and none waits for a lock on one. Only SQLite has no statistics, so its
//! tables are counted for a moment.

use std::{cmp::Reverse, time::Duration};

use anyhow::Result;

use super::read;
use crate::db::{Engine, Relation, RelationKind, Server};

/// More than these say nothing new.
const LARGEST_TABLES: usize = 6;
const COUNTING_TIME: Duration = Duration::from_secs(1);
/// Asking for the statistics of each collection must not go on for long after the page was closed.
const COLLECTIONS_TIME: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// Such as "17.6". None when the server does not say.
    pub version: Option<String>,
    /// What runs there, when it is more than the product in the URL, such as "TimescaleDB 2.32.3, PostgreSQL 17.6".
    pub product: Option<String>,
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableSize {
    pub schema: String,
    pub name: String,
    pub rows: Option<u64>,
    /// With its indexes.
    pub bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionUse {
    pub used: u64,
    pub allowed: u64,
}

/// Schemas that the tree leaves out unless the person asks for them.
#[derive(Clone, Debug, Default)]
pub struct SystemObjects {
    /// Sorted by schema, then by name.
    pub relations: Vec<Relation>,
    pub empty_schemas: Vec<String>,
}

pub async fn read_facts(server: &Server) -> Result<Facts> {
    let query = match server.engine() {
        Engine::Postgres => return read_postgres_facts(server).await,
        Engine::MongoDb => {
            let Server::MongoDb(mongodb) = server else { return Ok(Facts::default()) };
            let (version, bytes) = mongodb.version_and_bytes().await?;
            return Ok(Facts { version, bytes, product: None });
        }
        Engine::MySql => {
            "SELECT version(), sum(DATA_LENGTH + INDEX_LENGTH)
             FROM information_schema.TABLES WHERE TABLE_SCHEMA = database()"
        }
        Engine::ClickHouse => {
            "SELECT version(), sum(total_bytes) FROM system.tables WHERE database = currentDatabase()"
        }
        Engine::Sqlite => {
            "SELECT sqlite_version(), page_count * page_size FROM pragma_page_count, pragma_page_size"
        }
        Engine::Cassandra => "SELECT release_version, cluster_name FROM system.local",
        _ => {
            return match server {
                Server::Redis(engine) => engine.facts().await,
                Server::Elasticsearch(engine) => engine.facts().await,
                Server::Qdrant(engine) => engine.facts().await,
                _ => Ok(Facts::default()),
            };
        }
    };
    let rows = read::<2>(server, query).await?;
    let Some([version, bytes]) = rows.into_iter().next() else { return Ok(Facts::default()) };
    Ok(Facts { version: first_word(&version), bytes: bytes.parse().ok(), product: None })
}

/// Debian adds its package to a version, as in "17.6 (Debian 17.6-1.pgdg13+1)".
fn first_word(version: &str) -> Option<String> {
    version.split_whitespace().next().map(str::to_owned)
}

async fn read_postgres_facts(server: &Server) -> Result<Facts> {
    let query = "SELECT version(), current_setting('server_version'),
                        (SELECT extversion FROM pg_extension WHERE extname = 'timescaledb')";
    let rows = read::<3>(server, query).await?;
    let Some([about, version, timescaledb]) = rows.into_iter().next() else { return Ok(Facts::default()) };
    // It names a version of PostgreSQL that it is like, and has no function for the size.
    if let Some(cockroachdb) = cockroachdb_version(&about) {
        return Ok(Facts { product: Some(format!("CockroachDB {cockroachdb}")), ..Facts::default() });
    }
    let version = first_word(&version);
    let product = (!timescaledb.is_empty())
        .then(|| format!("TimescaleDB {timescaledb}, PostgreSQL {}", version.as_deref().unwrap_or_default()));
    let bytes = read::<1>(server, "SELECT pg_database_size(current_database())").await;
    let bytes = bytes.ok().and_then(|rows| rows.first()?[0].parse().ok());
    Ok(Facts { version, product, bytes })
}

/// From "CockroachDB CCL v25.4.24 (aarch64-unknown-linux-gnu, built 2026/12/16 04:52:02, go1.23.12)".
fn cockroachdb_version(about: &str) -> Option<&str> {
    let mut words = about.strip_prefix("CockroachDB")?.split_whitespace();
    words.find_map(|word| word.strip_prefix('v'))
}

/// A server without statistics leaves the bytes out.
fn largest_first(sizes: impl Iterator<Item = (Relation, Option<u64>, Option<u64>)>) -> Vec<TableSize> {
    let mut tables: Vec<TableSize> = sizes
        .map(|(relation, rows, bytes)| TableSize {
            schema: relation.schema,
            name: relation.name,
            rows,
            bytes,
        })
        .collect();
    tables.sort_by_key(|table| Reverse(table.bytes.or(table.rows)));
    tables.truncate(LARGEST_TABLES);
    tables
}

/// The largest first. Empty when the server has no sizes yet.
pub async fn largest_tables(server: &Server) -> Result<Vec<TableSize>> {
    let query = match server.engine() {
        // Counts the pages in the catalog. pg_total_relation_size would wait for every table that is locked.
        // The chunks of a TimescaleDB hypertable count for the hypertable.
        // shortcut: compressed chunks belong to a table of their own and are left out, add them when someone asks.
        Engine::Postgres => format!(
            "SELECT n.nspname, owner.relname, (sum(part.reltuples) FILTER (WHERE part.reltuples >= 0))::bigint,
                    sum(pages)::bigint * current_setting('block_size')::bigint
             FROM pg_class part JOIN pg_namespace place ON place.oid = part.relnamespace
             LEFT JOIN pg_inherits chunk ON chunk.inhrelid = part.oid AND place.nspname ~ '^_timescaledb_'
             JOIN pg_class owner ON owner.oid = coalesce(chunk.inhparent, part.oid)
             JOIN pg_namespace n ON n.oid = owner.relnamespace
             LEFT JOIN pg_class toast ON toast.oid = part.reltoastrelid
             CROSS JOIN LATERAL (
                 SELECT part.relpages::bigint + coalesce(toast.relpages, 0) + coalesce(sum(i.relpages), 0) AS pages
                 FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid WHERE x.indrelid = part.oid
             ) AS size
             WHERE part.relkind IN ('r', 'm')
               AND n.nspname <> 'information_schema' AND n.nspname !~ '^(pg_|_?timescaledb_)'
             GROUP BY owner.oid, n.nspname, owner.relname HAVING sum(pages) > 0
             ORDER BY sum(pages) DESC LIMIT {LARGEST_TABLES}"
        ),
        Engine::MySql => format!(
            "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_ROWS, DATA_LENGTH + INDEX_LENGTH AS size
             FROM information_schema.TABLES WHERE TABLE_SCHEMA = database() AND TABLE_TYPE = 'BASE TABLE'
             ORDER BY size DESC LIMIT {LARGEST_TABLES}"
        ),
        Engine::ClickHouse => format!(
            "SELECT database, name, total_rows, total_bytes FROM system.tables
             WHERE database = currentDatabase() AND total_bytes > 0
             ORDER BY total_bytes DESC LIMIT {LARGEST_TABLES}"
        ),
        Engine::Sqlite => {
            let Server::Sqlite(sqlite) = server else { return Ok(Vec::new()) };
            let counted = sqlite.count_rows(COUNTING_TIME).await?;
            return Ok(largest_first(counted.into_iter().map(|(table, rows)| (table, rows, None))));
        }
        Engine::MongoDb => {
            let Server::MongoDb(mongodb) = server else { return Ok(Vec::new()) };
            let sizes = tokio::time::timeout(COLLECTIONS_TIME, mongodb.collection_sizes()).await??;
            return Ok(largest_first(sizes.into_iter()));
        }
        _ => return Ok(Vec::new()),
    };
    let rows = read::<4>(server, &query).await?;
    let table = |[schema, name, rows, bytes]: [String; 4]| TableSize {
        schema,
        name,
        rows: rows.parse().ok(),
        bytes: bytes.parse().ok(),
    };
    Ok(rows.into_iter().map(table).collect())
}

/// None when the engine does not count them.
pub async fn connection_use(server: &Server) -> Result<Option<ConnectionUse>> {
    let query = match server.engine() {
        Engine::Postgres => {
            "SELECT count(*), current_setting('max_connections')
             FROM pg_stat_activity WHERE backend_type = 'client backend'"
        }
        Engine::MySql => {
            "SELECT VARIABLE_VALUE, @@max_connections
             FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Threads_connected'"
        }
        _ => return Ok(None),
    };
    let rows = read::<2>(server, query).await?;
    Ok(rows.into_iter().next().and_then(|[used, allowed]| {
        Some(ConnectionUse { used: used.parse().ok()?, allowed: allowed.parse().ok()? })
    }))
}

/// Whether the engine has schemas of its own that the tree leaves out.
pub fn has_system_objects(engine: Engine) -> bool {
    matches!(engine, Engine::Postgres | Engine::MySql | Engine::ClickHouse)
}

pub async fn system_objects(server: &Server) -> Result<SystemObjects> {
    let mut empty_schemas = Vec::new();
    let query = match server.engine() {
        Engine::Postgres => {
            let empty = "SELECT nspname FROM pg_namespace n
                WHERE nspname !~ '^pg_(toast|temp)' AND NOT EXISTS (
                    SELECT 1 FROM pg_class c WHERE c.relnamespace = n.oid AND c.relkind IN ('r', 'p', 'v', 'm', 'f'))
                ORDER BY nspname";
            empty_schemas = read::<1>(server, empty).await?.into_iter().map(|[name]| name).collect();
            "SELECT c.oid, n.nspname, c.relname, c.relkind
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND n.nspname !~ '^pg_(toast|temp)'
               AND (n.nspname IN ('information_schema', 'crdb_internal') OR n.nspname ~ '^(pg_|_?timescaledb_)')
             ORDER BY n.nspname, c.relname"
        }
        // The id is the quoted name, as for the other tables of these two.
        Engine::MySql => {
            "SELECT concat('`', TABLE_SCHEMA, '`.`', TABLE_NAME, '`'), TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE
             FROM information_schema.TABLES
             WHERE TABLE_SCHEMA IN ('information_schema', 'mysql', 'performance_schema', 'sys')
             ORDER BY TABLE_SCHEMA, TABLE_NAME"
        }
        Engine::ClickHouse => {
            "SELECT concat('`', database, '`.`', name, '`'), database, name, engine FROM system.tables
             WHERE database IN ('system', 'information_schema') ORDER BY database, name"
        }
        _ => return Ok(SystemObjects::default()),
    };
    let rows = read::<4>(server, query).await?;
    let relation = |[id, schema, name, kind]: [String; 4]| Relation {
        id,
        schema,
        name,
        // PostgreSQL says "v", MySQL "SYSTEM VIEW" and ClickHouse "View".
        kind: if kind.to_lowercase().contains('v') { RelationKind::View } else { RelationKind::Table },
        estimated_rows: None,
    };
    Ok(SystemObjects { relations: rows.into_iter().map(relation).collect(), empty_schemas })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cockroachdb_tells_its_own_version() {
        assert_eq!(
            cockroachdb_version("CockroachDB CCL v25.4.24 (aarch64, built 2026/12/16)"),
            Some("25.4.24")
        );
        assert_eq!(cockroachdb_version("PostgreSQL 17.6 on aarch64-unknown-linux-gnu"), None);
    }
}
