//! MySQL and MariaDB.

use anyhow::{Context as _, Result};

use super::{
    ColumnDetails, IndexDetails, Object, ObjectCount, ObjectKind, Structure, backtick, escaped_literal, read,
    read_definitions,
};
use crate::db::{Relation, RelationKind, Server};

pub async fn count_objects(server: &Server) -> Result<Vec<ObjectCount>> {
    let rows = read(
        server,
        "SELECT ROUTINE_SCHEMA, COUNT(*) FROM information_schema.ROUTINES
         WHERE ROUTINE_SCHEMA = DATABASE() GROUP BY ROUTINE_SCHEMA",
    )
    .await?;
    rows.into_iter()
        .map(|[schema, count]| Ok(ObjectCount { schema, kind: ObjectKind::Function, count: count.parse()? }))
        .collect()
}

/// Procedures too. The id starts with which of the two it is, because both may have the same name.
pub async fn list_functions(server: &Server, schema: &str) -> Result<Vec<Object>> {
    let rows = read(
        server,
        &format!(
            "SELECT CONCAT(ROUTINE_TYPE, ' ', ROUTINE_NAME), ROUTINE_SCHEMA, ROUTINE_NAME
             FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {} ORDER BY ROUTINE_NAME, ROUTINE_TYPE",
            escaped_literal(schema)
        ),
    )
    .await?;
    let objects =
        rows.into_iter().map(|[id, schema, name]| Object { id, schema, name, kind: ObjectKind::Function });
    Ok(objects.collect())
}

pub async fn function_statement(server: &Server, object: &Object) -> Result<String> {
    let kind = if object.id.starts_with("PROCEDURE ") { "PROCEDURE" } else { "FUNCTION" };
    let query = format!("SHOW CREATE {kind} {}.{}", backtick(&object.schema), backtick(&object.name));
    let [_name, _sql_mode, statement, _client, _connection, _database] =
        read(server, &query).await?.pop().context(said!("It no longer exists"))?;
    if statement.is_empty() {
        return Ok("-- This login may not read the source.".into());
    }
    Ok(statement)
}

pub async fn describe_relation(server: &Server, relation: &Relation) -> Result<Structure> {
    let schema = escaped_literal(&relation.schema);
    let name = escaped_literal(&relation.name);
    let columns = read(
        server,
        &format!(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY,
                    TRIM(CONCAT(COALESCE(COLUMN_DEFAULT, ''), ' ', EXTRA, ' ', COALESCE(GENERATION_EXPRESSION, ''))),
                    COLUMN_COMMENT
             FROM information_schema.COLUMNS
             WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {name} ORDER BY ORDINAL_POSITION"
        ),
    )
    .await?;
    let columns = columns.into_iter().map(|[name, data_type, is_nullable, key, default, comment]| {
        let (is_nullable, is_in_key) = (is_nullable == "YES", key == "PRI");
        ColumnDetails { name, data_type, is_nullable, is_in_key, default, comment }
    });
    // An index on an expression has no column name.
    let indexes = read(
        server,
        &format!(
            "SELECT INDEX_NAME, MIN(NON_UNIQUE), MIN(INDEX_TYPE),
                    GROUP_CONCAT(COALESCE(COLUMN_NAME, '(expression)') ORDER BY SEQ_IN_INDEX SEPARATOR ', ')
             FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {name}
             GROUP BY INDEX_NAME ORDER BY INDEX_NAME <> 'PRIMARY', INDEX_NAME"
        ),
    )
    .await?;
    let indexes = indexes.into_iter().map(|[name, non_unique, index_type, columns]| {
        let unique = if non_unique == "0" { "UNIQUE " } else { "" };
        // Sizes and uses are only visible to an administrator.
        IndexDetails {
            name,
            definition: format!("{unique}{index_type} ({columns})"),
            bytes: None,
            uses: None,
        }
    });
    let constraints = read_definitions(
        server,
        &format!(
            "SELECT t.CONSTRAINT_NAME, CONCAT(t.CONSTRAINT_TYPE, ' (',
                    GROUP_CONCAT(k.COLUMN_NAME ORDER BY k.ORDINAL_POSITION SEPARATOR ', '), ')')
             FROM information_schema.TABLE_CONSTRAINTS t
             JOIN information_schema.KEY_COLUMN_USAGE k
               ON k.CONSTRAINT_SCHEMA = t.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = t.CONSTRAINT_NAME
              AND k.TABLE_SCHEMA = t.TABLE_SCHEMA AND k.TABLE_NAME = t.TABLE_NAME
             WHERE t.TABLE_SCHEMA = {schema} AND t.TABLE_NAME = {name}
               AND t.CONSTRAINT_TYPE IN ('PRIMARY KEY', 'UNIQUE')
             GROUP BY t.CONSTRAINT_NAME, t.CONSTRAINT_TYPE
             ORDER BY t.CONSTRAINT_TYPE <> 'PRIMARY KEY', t.CONSTRAINT_NAME"
        ),
    )
    .await?;
    let foreign_key = |shown_name: &str, scope: &str| {
        format!(
            "SELECT {shown_name}, CONCAT('FOREIGN KEY (', GROUP_CONCAT(COLUMN_NAME ORDER BY ORDINAL_POSITION SEPARATOR ', '),
                    ') REFERENCES ', REFERENCED_TABLE_NAME, ' (',
                    GROUP_CONCAT(REFERENCED_COLUMN_NAME ORDER BY ORDINAL_POSITION SEPARATOR ', '), ')')
             FROM information_schema.KEY_COLUMN_USAGE
             WHERE {scope} AND REFERENCED_TABLE_NAME IS NOT NULL
             GROUP BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, REFERENCED_TABLE_NAME ORDER BY 1"
        )
    };
    let own = foreign_key("CONSTRAINT_NAME", &format!("TABLE_SCHEMA = {schema} AND TABLE_NAME = {name}"));
    let incoming = foreign_key(
        "TABLE_NAME",
        &format!("REFERENCED_TABLE_SCHEMA = {schema} AND REFERENCED_TABLE_NAME = {name}"),
    );
    let triggers = read_definitions(
        server,
        &format!(
            "SELECT TRIGGER_NAME, CONCAT(ACTION_TIMING, ' ', EVENT_MANIPULATION, ' ', ACTION_STATEMENT)
             FROM information_schema.TRIGGERS
             WHERE EVENT_OBJECT_SCHEMA = {schema} AND EVENT_OBJECT_TABLE = {name} ORDER BY TRIGGER_NAME"
        ),
    )
    .await?;
    Ok(Structure {
        columns: columns.collect(),
        indexes: indexes.collect(),
        constraints,
        references: read_definitions(server, &own).await?,
        referenced_by: read_definitions(server, &incoming).await?,
        triggers,
        statement: create_statement(server, relation).await?,
        ..Structure::default()
    })
}

async fn create_statement(server: &Server, relation: &Relation) -> Result<String> {
    let name = format!("{}.{}", backtick(&relation.schema), backtick(&relation.name));
    if relation.kind == RelationKind::View {
        let [_name, statement, _client, _connection] = read(server, &format!("SHOW CREATE VIEW {name}"))
            .await?
            .pop()
            .context(said!("It no longer exists"))?;
        return Ok(statement);
    }
    let [_name, statement] = read(server, &format!("SHOW CREATE TABLE {name}"))
        .await?
        .pop()
        .context(said!("It no longer exists"))?;
    Ok(statement)
}
