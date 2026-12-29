//! Cassandra and ScyllaDB. The key decides everything there: its first part where a row is stored, the rest in
//! which order.

use anyhow::Result;

use super::{ColumnDetails, Fact, IndexDetails, Quantity, Structure, read};
use crate::db::{Relation, Server};

struct ColumnRow {
    name: String,
    data_type: String,
    /// "partition_key", "clustering", "static" or "regular".
    kind: String,
    /// "asc" or "desc" for a clustering column.
    order: String,
}

/// In the order of the key, and the others by name.
async fn columns_of(server: &Server, relation: &Relation) -> Result<Vec<ColumnRow>> {
    let rows = read::<5>(
        server,
        &format!(
            "SELECT column_name, type, kind, clustering_order, position FROM system_schema.columns {}",
            of_table(relation)
        ),
    )
    .await?;
    let mut columns: Vec<_> = rows
        .into_iter()
        .map(|[name, data_type, kind, order, position]| {
            let place = match kind.as_str() {
                "partition_key" => 0,
                "clustering" => 1,
                _ => 2,
            };
            let position: i32 = position.parse().unwrap_or_default();
            ((place, position, name.clone()), ColumnRow { name, data_type, kind, order })
        })
        .collect();
    columns.sort_by(|(one, _), (other, _)| one.cmp(other));
    Ok(columns.into_iter().map(|(_, column)| column).collect())
}

pub async fn partition_key(server: &Server, relation: &Relation) -> Result<Vec<String>> {
    let columns = columns_of(server, relation).await?.into_iter();
    Ok(columns.filter(|column| column.kind == "partition_key").map(|column| column.name).collect())
}

pub async fn describe_relation(server: &Server, relation: &Relation) -> Result<Structure> {
    let columns = columns_of(server, relation).await?;
    let names_of = |kind: &str| {
        let names = columns.iter().filter(|column| column.kind == kind).map(|column| match kind {
            "clustering" if column.order == "desc" => tr!("%{column} descending", column = column.name),
            _ => column.name.clone(),
        });
        names.collect::<Vec<_>>().join(", ")
    };
    let facts = [
        (tr!("Partition key, where a row is stored"), names_of("partition_key")),
        (tr!("Clustering key, the order inside a partition"), names_of("clustering")),
    ];
    let facts = facts.into_iter().filter(|(_, names)| !names.is_empty());
    let facts = facts.map(|(name, names)| Fact { name, value: Quantity::Text(names) }).collect();

    let indexes = read::<3>(
        server,
        &format!("SELECT index_name, kind, options FROM system_schema.indexes {}", of_table(relation)),
    )
    .await?;
    let indexes = indexes.into_iter().map(|[name, kind, options]| IndexDetails {
        name,
        definition: format!("{} {options}", kind.to_lowercase()),
        bytes: None,
        uses: None,
    });
    let indexes = indexes.collect();
    let columns = columns.into_iter().map(|column| {
        let comment = match column.kind.as_str() {
            "partition_key" => tr!("partition key"),
            "clustering" => tr!("clustering key"),
            "static" => tr!("one value for the whole partition"),
            _ => String::new(),
        };
        ColumnDetails {
            is_in_key: matches!(column.kind.as_str(), "partition_key" | "clustering"),
            is_nullable: true,
            name: column.name,
            data_type: column.data_type,
            default: String::new(),
            comment: comment.to_owned(),
        }
    });
    Ok(Structure { facts, columns: columns.collect(), indexes, ..Structure::default() })
}

/// CQL has no backslash escapes.
fn of_table(relation: &Relation) -> String {
    let quoted = |text: &str| format!("'{}'", text.replace('\'', "''"));
    format!("WHERE keyspace_name = {} AND table_name = {}", quoted(&relation.schema), quoted(&relation.name))
}
