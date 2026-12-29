//! ClickHouse has no foreign keys, constraints that matter to a reader, or triggers. Its keys are part of the
//! statement.

use anyhow::{Context as _, Result};

use super::{
    ColumnDetails, Fact, IndexDetails, Partition, Quantity, Structure, backtick, escaped_literal, read,
};
use crate::db::{Relation, Server};

/// More than these are read in the query screen.
const MAX_PARTITIONS: usize = 100;

pub async fn describe_relation(server: &Server, relation: &Relation) -> Result<Structure> {
    let database = escaped_literal(&relation.schema);
    let name = escaped_literal(&relation.name);
    let columns = read(
        server,
        &format!(
            "SELECT name, type, is_in_primary_key,
                    if(default_kind IN ('', 'DEFAULT'), default_expression, concat(default_kind, ' ', default_expression)),
                    comment
             FROM system.columns WHERE database = {database} AND table = {name} ORDER BY position"
        ),
    )
    .await?;
    let columns = columns.into_iter().map(|[name, data_type, is_in_key, default, comment]| {
        let is_nullable =
            data_type.starts_with("Nullable(") || data_type.contains("LowCardinality(Nullable(");
        ColumnDetails { name, data_type, is_nullable, is_in_key: is_in_key == "1", default, comment }
    });
    let indexes = read(
        server,
        &format!(
            "SELECT name, concat(expr, ' TYPE ', type_full, ' GRANULARITY ', toString(granularity)),
                    data_compressed_bytes
             FROM system.data_skipping_indices WHERE database = {database} AND table = {name} ORDER BY name"
        ),
    )
    .await?;
    let indexes = indexes.into_iter().map(|[name, definition, bytes]| IndexDetails {
        name,
        definition,
        bytes: bytes.parse().ok(),
        uses: None,
    });
    let query = format!(
        "SHOW CREATE TABLE {}.{}",
        backtick(&relation.schema.replace('\\', "\\\\")),
        backtick(&relation.name.replace('\\', "\\\\"))
    );
    let [statement] = read(server, &query).await?.pop().context(said!("It no longer exists"))?;
    // A login may read the table without being allowed to see how it is stored.
    let facts = facts_of(server, &database, &name).await.unwrap_or_default();
    let partitions = partitions_of(server, &database, &name).await.unwrap_or_default();
    Ok(Structure {
        facts,
        partitions,
        columns: columns.collect(),
        indexes: indexes.collect(),
        statement,
        ..Structure::default()
    })
}

async fn facts_of(server: &Server, database: &str, name: &str) -> Result<Vec<Fact>> {
    let place = format!("database = {database} AND table = {name}");
    let table = format!(
        "SELECT engine, sorting_key, partition_key, primary_key FROM system.tables
         WHERE database = {database} AND name = {name}"
    );
    let stored = format!(
        "SELECT count(), sum(rows), sum(data_compressed_bytes), sum(data_uncompressed_bytes)
         FROM system.parts WHERE active AND {place}"
    );
    let (table, stored) = tokio::try_join!(read::<4>(server, &table), read::<4>(server, &stored))?;
    let mut facts = Vec::new();
    for [engine, sorting_key, partition_key, primary_key] in table {
        let is_own_primary_key = primary_key != sorting_key;
        let texts = [
            (tr!("Engine"), engine),
            (tr!("Order by"), sorting_key),
            (tr!("Partition by"), partition_key),
            (tr!("Primary key"), if is_own_primary_key { primary_key } else { String::new() }),
        ];
        let texts = texts.into_iter().filter(|(_, text)| !text.is_empty());
        facts.extend(texts.map(|(name, text)| Fact { name, value: Quantity::Text(text) }));
    }
    for [parts, rows, compressed, uncompressed] in stored {
        let number = |text: &str| text.parse::<u64>().unwrap_or_default();
        // Views and tables in memory have no parts.
        if number(&parts) == 0 {
            continue;
        }
        facts.extend([
            Fact { name: tr!("Rows"), value: Quantity::Count(number(&rows)) },
            Fact { name: tr!("Parts"), value: Quantity::Count(number(&parts)) },
            Fact { name: tr!("Compressed"), value: Quantity::Bytes(number(&compressed)) },
            Fact { name: tr!("Uncompressed"), value: Quantity::Bytes(number(&uncompressed)) },
        ]);
    }
    Ok(facts)
}

/// The newest first, as most tables are partitioned by time. Empty for a table in one piece.
async fn partitions_of(server: &Server, database: &str, name: &str) -> Result<Vec<Partition>> {
    let rows = read::<4>(
        server,
        &format!(
            "SELECT partition, count(), sum(rows), sum(bytes_on_disk) FROM system.parts
             WHERE active AND database = {database} AND table = {name} AND partition != 'tuple()'
             GROUP BY partition ORDER BY partition DESC LIMIT {MAX_PARTITIONS}"
        ),
    )
    .await?;
    let partition = |[name, parts, rows, bytes]: [String; 4]| -> Result<Partition> {
        Ok(Partition { name, parts: parts.parse()?, rows: rows.parse()?, bytes: bytes.parse()? })
    };
    rows.into_iter().map(partition).collect()
}
