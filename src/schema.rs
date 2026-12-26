//! The names in a database, for code suggestions and for the assistant.

use std::fmt::Write as _;

use anyhow::{Result, bail};

use crate::db::{Engine, Row, Server};

/// Enough for a large application, and a few megabytes at most.
const MAX_COLUMNS: usize = 5_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Schema {
    pub tables: Vec<SchemaTable>,
    /// The database has more columns than are listed.
    pub is_cut: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SchemaTable {
    pub schema: String,
    pub name: String,
    pub columns: Vec<SchemaColumn>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SchemaColumn {
    pub name: String,
    pub data_type: String,
}

pub async fn read_schema(server: &Server) -> Result<Schema> {
    let columns_query = match server.engine() {
        Engine::Postgres => {
            "select n.nspname, c.relname, a.attname, format_type(a.atttypid, a.atttypmod)
             from pg_attribute a
             join pg_class c on c.oid = a.attrelid
             join pg_namespace n on n.oid = c.relnamespace
             where a.attnum > 0 and not a.attisdropped and c.relkind in ('r', 'p', 'v', 'm', 'f')
               and c.relispartition is not true
               and n.nspname not in ('information_schema', 'crdb_internal') and n.nspname not like 'pg\\_%'
             order by 1, 2, a.attnum"
        }
        Engine::MySql => {
            "select table_schema, table_name, column_name, column_type
             from information_schema.columns where table_schema = database()
             order by table_name, ordinal_position"
        }
        Engine::ClickHouse => {
            "select database, table, name, type from system.columns
             where database = currentDatabase() order by table, position"
        }
        Engine::Sqlite => {
            "select t.schema, t.name, c.name, c.type
             from pragma_table_list t join pragma_table_xinfo(t.name, t.schema) c
             where t.type <> 'shadow' and t.name not like 'sqlite\\_%' escape '\\' and c.hidden <> 1
             order by t.schema, t.name, c.cid"
        }
        Engine::SqlServer => {
            "select table_schema, table_name, column_name, data_type from information_schema.columns
             order by table_schema, table_name, ordinal_position"
        }
        Engine::MongoDb | Engine::Redis | Engine::Qdrant | Engine::Cassandra | Engine::Elasticsearch => {
            let relations = server.relations().await?;
            let tables = relations.into_iter().map(|relation| SchemaTable {
                schema: relation.schema,
                name: relation.name,
                columns: Vec::new(),
            });
            return Ok(Schema { tables: tables.collect(), is_cut: false });
        }
    };
    let columns = server.run(columns_query, MAX_COLUMNS).await?;
    Ok(Schema { tables: group_columns(columns.rows)?, is_cut: columns.is_cut })
}

/// Rows of schema, table, column and type, with the columns of a table together.
fn group_columns(rows: Vec<Row>) -> Result<Vec<SchemaTable>> {
    let mut tables: Vec<SchemaTable> = Vec::new();
    for row in rows {
        let Ok([Some(schema), Some(table), Some(name), Some(data_type)]) = <[_; 4]>::try_from(row) else {
            bail!("The server described a column in an unexpected way");
        };
        let column = SchemaColumn { name, data_type };
        match tables.last_mut() {
            Some(last) if last.schema == schema && last.name == table => last.columns.push(column),
            _ => tables.push(SchemaTable { schema, name: table, columns: vec![column] }),
        }
    }
    Ok(tables)
}

impl Schema {
    /// One line per table, such as "public.orders(id bigint, total numeric)".
    pub fn describe(&self) -> String {
        let mut text = String::new();
        for table in &self.tables {
            let columns: Vec<_> =
                table.columns.iter().map(|column| format!("{} {}", column.name, column.data_type)).collect();
            _ = writeln!(text, "{}.{}({})", table.schema, table.name, columns.join(", "));
        }
        if self.is_cut {
            text.push_str("There are more tables than are listed here.\n");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_each_table_on_one_line() {
        let row = |values: [&str; 4]| values.map(|value| Some(value.to_owned())).to_vec();
        let rows = vec![
            row(["public", "a", "id", "bigint"]),
            row(["public", "a", "name", "text"]),
            row(["public", "b", "id", "int"]),
        ];
        let schema = Schema { tables: group_columns(rows).unwrap(), is_cut: false };
        assert_eq!(schema.describe(), "public.a(id bigint, name text)\npublic.b(id int)\n");
        assert_eq!(Schema::default().describe(), "");
        assert!(group_columns(vec![vec![None]]).is_err());
    }
}
