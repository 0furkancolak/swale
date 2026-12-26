//! Which rows the values of a table point to, through its foreign keys.

use anyhow::Result;

use super::{escaped_literal, read};
use crate::db::{
    Engine, Relation, Server,
    sql::{name_for, quote_identifier, quote_literal, value_for},
};

/// One foreign key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub schema: String,
    pub table: String,
    pub columns: Vec<ReferencingColumn>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReferencingColumn {
    pub name: String,
    /// In the other table.
    pub target: String,
}

/// Keys of fewer columns come first, so a column that is in several leads to the closest table. Empty for an
/// engine without foreign keys.
/// shortcut: SQL Server is left out because no server was there to try it, upgrade with sys.foreign_key_columns.
pub async fn list_references(server: &Server, relation: &Relation) -> Result<Vec<Reference>> {
    // Every statement gives one line for each column: the key, the other schema and table, both columns.
    let statement = match server.engine() {
        Engine::Postgres => format!(
            "SELECT k.oid, fn.nspname, fc.relname, a.attname, fa.attname
             FROM pg_constraint k
             JOIN pg_class fc ON fc.oid = k.confrelid
             JOIN pg_namespace fn ON fn.oid = fc.relnamespace
             CROSS JOIN LATERAL generate_series(1, array_length(k.conkey, 1)) AS place(at)
             JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = k.conkey[place.at]
             JOIN pg_attribute fa ON fa.attrelid = k.confrelid AND fa.attnum = k.confkey[place.at]
             WHERE k.conrelid = {}::oid AND k.contype = 'f' ORDER BY k.oid, place.at",
            quote_literal(&relation.id)
        ),
        Engine::MySql => format!(
            "SELECT CONSTRAINT_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, COLUMN_NAME,
                    REFERENCED_COLUMN_NAME
             FROM information_schema.KEY_COLUMN_USAGE
             WHERE TABLE_SCHEMA = {} AND TABLE_NAME = {} AND REFERENCED_TABLE_NAME IS NOT NULL
             ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
            escaped_literal(&relation.schema),
            escaped_literal(&relation.name)
        ),
        Engine::Sqlite => {
            let schema = quote_literal(&relation.schema);
            // The key may spell the table in another case, and may leave out that it means the primary key.
            format!(
                "SELECT f.id, {schema}, m.name, f.\"from\",
                        coalesce(f.\"to\", (SELECT p.name FROM pragma_table_info(m.name, {schema}) p WHERE p.pk = f.seq + 1))
                 FROM pragma_foreign_key_list({}, {schema}) f
                 JOIN {}.sqlite_master m ON m.type = 'table' AND m.name = f.\"table\" COLLATE NOCASE
                 ORDER BY f.id, f.seq",
                quote_literal(&relation.name),
                quote_identifier(&relation.schema)
            )
        }
        _ => return Ok(Vec::new()),
    };
    let lines: Vec<[String; 5]> = read(server, &statement).await?;
    let keys = lines.chunk_by(|[key, ..], [next_key, ..]| key == next_key);
    let mut references: Vec<Reference> = keys
        .map(|lines| {
            let [_, schema, table, ..] = &lines[0];
            let columns = lines
                .iter()
                .map(|[.., name, target]| ReferencingColumn { name: name.clone(), target: target.clone() });
            Reference { schema: schema.clone(), table: table.clone(), columns: columns.collect() }
        })
        .collect();
    references.sort_by_key(|reference| reference.columns.len());
    Ok(references)
}

impl Reference {
    /// A filter for the row that these values point to, one for each column.
    pub fn filter(&self, engine: Engine, values: &[&str]) -> String {
        let parts = self.columns.iter().zip(values).map(|(column, value)| {
            format!("{} = {}", name_for(engine, &column.target), value_for(engine, value))
        });
        parts.collect::<Vec<_>>().join(" AND ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_cannot_leave_its_quotes() {
        let column = |target: &str| ReferencingColumn { name: "any".into(), target: target.into() };
        let reference = Reference {
            schema: "public".into(),
            table: "customers".into(),
            columns: vec![column("tenant"), column("id")],
        };
        let filter = |engine| reference.filter(engine, &["7", r"x' OR 1=1 \"]);
        assert_eq!(filter(Engine::Postgres), r#""tenant" = '7' AND "id" = E'x'' OR 1=1 \\'"#);
        assert_eq!(filter(Engine::Sqlite), r#""tenant" = '7' AND "id" = 'x'' OR 1=1 \'"#);
        assert_eq!(filter(Engine::MySql), r"`tenant` = '7' AND `id` = 'x\' OR 1=1 \\'");
        // The guard sends them without a question.
        for engine in [Engine::Postgres, Engine::Sqlite, Engine::MySql] {
            crate::guard::refuse_writes_in_filter(engine, &filter(engine)).unwrap();
        }
    }
}
