//! How much room tables take, tidying them up, extensions and server settings.

use anyhow::{Result, bail};

use super::{
    Effect, Step,
    names::{identifier, qualified},
};
use crate::db::{Engine, QueryResult, Server};

const MAX_ROWS: usize = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Analyze,
    Vacuum,
    VacuumFull,
    Reindex,
    Optimize,
}

impl Action {
    pub fn all(engine: Engine) -> &'static [Self] {
        match engine {
            Engine::Postgres => &[Self::Analyze, Self::Vacuum, Self::VacuumFull, Self::Reindex],
            Engine::MySql => &[Self::Analyze, Self::Optimize],
            _ => &[],
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Analyze => tr!("Analyze"),
            Self::Vacuum => tr!("Vacuum"),
            Self::VacuumFull => tr!("Vacuum full"),
            Self::Reindex => tr!("Reindex"),
            Self::Optimize => tr!("Optimize"),
        }
    }

    /// Why someone would do this.
    pub fn purpose(self) -> String {
        match self {
            Self::Analyze => tr!("Counts the values again, so the server plans queries better."),
            Self::Vacuum => tr!("Makes the room of deleted rows usable again."),
            Self::VacuumFull => tr!("Gives the room of deleted rows back to the disk."),
            Self::Reindex => tr!("Builds the indexes again without the room they waste."),
            Self::Optimize => tr!("Writes the table again without the room of deleted rows."),
        }
    }
}

/// `version` is the major version of the server.
pub fn maintain(
    engine: Engine,
    version: u32,
    action: Action,
    schema: &str,
    table: &str,
) -> Result<Vec<Step>> {
    let name = qualified(engine, schema, table);
    // PostgreSQL can build indexes next to the old ones since version 12.
    let is_concurrent = version >= 12;
    Ok(vec![match (engine, action) {
        (Engine::Postgres, Action::Analyze) => Step::with_effect(format!("ANALYZE {name}"), Effect::Slow),
        (Engine::Postgres, Action::Vacuum) => {
            Step::with_effect(format!("VACUUM (ANALYZE) {name}"), Effect::Slow).outside_transaction()
        }
        (Engine::Postgres, Action::VacuumFull) => {
            Step::with_effect(format!("VACUUM (FULL, ANALYZE) {name}"), Effect::Rewrites)
                .outside_transaction()
        }
        (Engine::Postgres, Action::Reindex) if is_concurrent => {
            Step::with_effect(format!("REINDEX TABLE CONCURRENTLY {name}"), Effect::Slow)
                .outside_transaction()
        }
        (Engine::Postgres, Action::Reindex) => {
            Step::with_effect(format!("REINDEX TABLE {name}"), Effect::BlocksWrites)
        }
        (Engine::MySql, Action::Analyze) => Step::with_effect(format!("ANALYZE TABLE {name}"), Effect::Slow),
        (Engine::MySql, Action::Optimize) => {
            Step::with_effect(format!("OPTIMIZE TABLE {name}"), Effect::Slow)
        }
        (engine, action) => bail!(said!(
            "%{engine} does not know %{action}",
            engine = engine.label(),
            action = action.label()
        )),
    }])
}

/// Table, rows, size of the rows, size of the indexes, all of it, and what is wasted. Largest first.
pub async fn table_sizes(server: &Server) -> Result<QueryResult> {
    let query = match server.engine() {
        Engine::Postgres => {
            r#"SELECT n.nspname AS "schema", c.relname AS "table", greatest(c.reltuples, 0)::bigint AS "rows",
                      pg_table_size(c.oid) AS "table_bytes", pg_indexes_size(c.oid) AS "index_bytes",
                      pg_total_relation_size(c.oid) AS "total_bytes", s.n_dead_tup AS "dead_rows",
                      greatest(s.last_vacuum, s.last_autovacuum)::timestamp(0) AS "last_vacuum",
                      greatest(s.last_analyze, s.last_autoanalyze)::timestamp(0) AS "last_analyze"
               FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
               LEFT JOIN pg_stat_all_tables s ON s.relid = c.oid
               WHERE c.relkind IN ('r', 'm') AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
               ORDER BY 6 DESC, 1, 2"#
        }
        Engine::MySql => {
            "SELECT TABLE_SCHEMA AS `schema`, TABLE_NAME AS `table`, TABLE_ROWS AS `rows`,
                    DATA_LENGTH AS `table_bytes`, INDEX_LENGTH AS `index_bytes`,
                    DATA_LENGTH + INDEX_LENGTH AS `total_bytes`, DATA_FREE AS `free_bytes`, ENGINE AS `engine`
             FROM information_schema.TABLES
             WHERE TABLE_TYPE = 'BASE TABLE'
               AND TABLE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
               AND TABLE_SCHEMA = COALESCE(DATABASE(), TABLE_SCHEMA)
             ORDER BY 6 DESC, 1, 2"
        }
        Engine::ClickHouse => {
            "SELECT database AS schema, table, sum(rows) AS rows, sum(data_compressed_bytes) AS table_bytes,
                    sum(primary_key_bytes_in_memory) AS index_bytes, sum(bytes_on_disk) AS total_bytes
             FROM system.parts WHERE active AND database = currentDatabase()
             GROUP BY database, table ORDER BY total_bytes DESC"
        }
        other => bail!(said!("%{other} does not say how large its tables are", other = other.label())),
    };
    server.run(query, MAX_ROWS).await
}

pub async fn index_sizes(server: &Server) -> Result<QueryResult> {
    let query = match server.engine() {
        Engine::Postgres => {
            r#"SELECT n.nspname AS "schema", t.relname AS "table", c.relname AS "index",
                      pg_relation_size(c.oid) AS "bytes", s.idx_scan AS "scans", i.indisvalid AS "valid",
                      pg_get_indexdef(c.oid) AS "definition"
               FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_class t ON t.oid = i.indrelid
               JOIN pg_namespace n ON n.oid = t.relnamespace
               LEFT JOIN pg_stat_all_indexes s ON s.indexrelid = c.oid
               WHERE n.nspname <> 'information_schema' AND n.nspname !~ '^pg_' AND c.relkind = 'i'
               ORDER BY 4 DESC, 1, 2, 3"#
        }
        Engine::MySql => {
            // Only administrators may read the table that holds the sizes.
            "SELECT TABLE_SCHEMA AS `schema`, TABLE_NAME AS `table`, INDEX_NAME AS `index`,
                    GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ', ') AS `columns`,
                    MAX(CARDINALITY) AS `different_values`, MAX(NON_UNIQUE) = 0 AS `unique`
             FROM information_schema.STATISTICS
             WHERE TABLE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
               AND TABLE_SCHEMA = COALESCE(DATABASE(), TABLE_SCHEMA)
             GROUP BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME ORDER BY 1, 2, 3"
        }
        other => bail!(said!("%{other} does not list its indexes", other = other.label())),
    };
    server.run(query, MAX_ROWS).await
}

/// The settings of the server, to read.
pub async fn settings(server: &Server) -> Result<QueryResult> {
    let query = match server.engine() {
        Engine::Postgres => {
            r#"SELECT name, setting || coalesce(' ' || nullif(unit, ''), '') AS "value", boot_val AS "default",
                      pending_restart AS "needs_restart", short_desc AS "meaning"
               FROM pg_settings ORDER BY category, name"#
        }
        Engine::MySql => "SHOW GLOBAL VARIABLES",
        Engine::ClickHouse => {
            "SELECT name, value, default, changed, description FROM system.settings ORDER BY changed DESC, name"
        }
        other => bail!(said!("%{other} does not list its settings", other = other.label())),
    };
    server.run(query, MAX_ROWS).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extension {
    pub name: String,
    /// None when it is not installed in this database.
    pub installed: Option<String>,
    pub available: String,
    pub purpose: String,
}

/// Only PostgreSQL has them.
pub async fn extensions(server: &Server) -> Result<Vec<Extension>> {
    let query = "SELECT name, coalesce(default_version, ''), coalesce(comment, ''), installed_version
                 FROM pg_available_extensions ORDER BY installed_version IS NULL, name";
    let result = server.run(query, MAX_ROWS).await?;
    let extensions = result.rows.into_iter().map(|row| {
        let Ok([Some(name), Some(available), Some(purpose), installed]) = <[_; 4]>::try_from(row) else {
            bail!(said!("The server described an extension in an unexpected way"));
        };
        Ok(Extension { name, installed, available, purpose })
    });
    extensions.collect()
}

pub fn install_extension(name: &str) -> Vec<Step> {
    vec![Step::quick(format!("CREATE EXTENSION {}", identifier(Engine::Postgres, name)))]
}

pub fn update_extension(name: &str) -> Vec<Step> {
    vec![Step::quick(format!("ALTER EXTENSION {} UPDATE", identifier(Engine::Postgres, name)))]
}

pub fn drop_extension(name: &str) -> Vec<Step> {
    vec![Step::quick(format!("DROP EXTENSION {} RESTRICT", identifier(Engine::Postgres, name)))]
}
