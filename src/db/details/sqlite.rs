//! SQLite keeps the statement that made each thing.

use anyhow::Result;

use super::{ColumnDetails, IndexDetails, Structure, read, read_definitions};
use crate::db::{
    Relation, Server,
    sql::{quote_identifier, quote_literal},
};

pub async fn describe_relation(server: &Server, relation: &Relation) -> Result<Structure> {
    let catalog = format!("{}.sqlite_master", quote_identifier(&relation.schema));
    let schema = quote_literal(&relation.schema);
    let name = quote_literal(&relation.name);
    let columns = read(
        server,
        &format!(
            "SELECT name, type, \"notnull\", pk, dflt_value, hidden
             FROM pragma_table_xinfo({name}, {schema}) WHERE hidden <> 1 ORDER BY cid"
        ),
    )
    .await?;
    let columns = columns.into_iter().map(|[name, data_type, is_required, key_place, default, hidden]| {
        let is_generated = matches!(hidden.as_str(), "2" | "3");
        ColumnDetails {
            name,
            data_type,
            is_nullable: is_required == "0",
            is_in_key: key_place != "0",
            default: if is_generated { "GENERATED".into() } else { default },
            comment: String::new(),
        }
    });
    // One that a constraint made has no statement.
    let indexes = read(
        server,
        &format!(
            "SELECT l.name, coalesce(m.sql,
                    (SELECT 'UNIQUE (' || group_concat(name, ', ') || ')' FROM pragma_index_info(l.name, {schema})))
             FROM pragma_index_list({name}, {schema}) l
             LEFT JOIN {catalog} m ON m.type = 'index' AND m.name = l.name ORDER BY l.name"
        ),
    )
    .await?;
    let indexes = indexes.into_iter().map(|[name, definition]| IndexDetails {
        name,
        definition,
        bytes: None,
        uses: None,
    });
    const FOREIGN_KEY: &str =
        "'FOREIGN KEY (' || group_concat(f.\"from\", ', ') || ') REFERENCES ' || f.\"table\"
        || coalesce(' (' || group_concat(f.\"to\", ', ') || ')', '')
        || CASE f.on_delete WHEN 'NO ACTION' THEN '' ELSE ' ON DELETE ' || f.on_delete END";
    let references = read_definitions(
        server,
        &format!(
            "SELECT f.\"table\", {FOREIGN_KEY} FROM pragma_foreign_key_list({name}, {schema}) f GROUP BY f.id"
        ),
    )
    .await?;
    // Names are compared without case here, as SQLite does itself.
    let referenced_by = read_definitions(
        server,
        &format!(
            "SELECT m.name, {FOREIGN_KEY} FROM {catalog} m JOIN pragma_foreign_key_list(m.name, {schema}) f
             WHERE m.type = 'table' AND f.\"table\" = {name} COLLATE NOCASE GROUP BY m.name, f.id ORDER BY m.name"
        ),
    )
    .await?;
    let belonging = format!("tbl_name = {name} COLLATE NOCASE AND sql IS NOT NULL");
    let triggers = read_definitions(
        server,
        &format!("SELECT name, sql FROM {catalog} WHERE type = 'trigger' AND {belonging} ORDER BY name"),
    )
    .await?;
    let statements: Vec<[String; 1]> = read(
        server,
        &format!(
            "SELECT sql FROM {catalog} WHERE {belonging}
             ORDER BY type NOT IN ('table', 'view'), type, name"
        ),
    )
    .await?;
    let statements: Vec<String> =
        statements.into_iter().map(|[statement]| format!("{statement};\n")).collect();
    Ok(Structure {
        columns: columns.collect(),
        indexes: indexes.collect(),
        references,
        referenced_by,
        triggers,
        statement: statements.join("\n"),
        ..Structure::default()
    })
}
