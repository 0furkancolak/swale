//! Finds the rows closest to a given one.

use anyhow::{Context as _, Result, bail};

use super::{
    Column, MAX_CELL_CHARS, QueryResult, Table,
    postgres::Postgres,
    qdrant::{self, Qdrant},
    sql::{quote_identifier, quote_literal},
};

/// How pgvector compares two vectors. The smallest value is the closest row for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distance {
    Euclidean,
    Cosine,
    /// Negative, so that the smallest is still the closest.
    InnerProduct,
}

impl Distance {
    pub fn operator(self) -> &'static str {
        match self {
            Self::Euclidean => "<->",
            Self::Cosine => "<=>",
            Self::InnerProduct => "<#>",
        }
    }
}

/// Whether the functions here can search by this column of a Qdrant or PostgreSQL table.
pub fn is_vector(column: &Column) -> bool {
    pgvector_schema(column).is_some() || qdrant::is_vector(column)
}

/// The points closest to the one with this id, best first and without the point itself. The collection decides how
/// they are compared. A score column comes first and the vectors are left out.
pub async fn nearest_points(
    server: &Qdrant,
    table: &Table,
    id: &str,
    vector: &Column,
    max_rows: usize,
) -> Result<QueryResult> {
    let columns: Vec<Column> =
        table.columns.iter().filter(|column| !qdrant::is_vector(column)).cloned().collect();
    let nearest = server.nearest(&table.relation.name, id, vector, &columns, max_rows).await?;
    let rows = nearest.into_iter().map(|(score, row)| [vec![score], row].concat()).collect();
    Ok(QueryResult { columns: with_score("score", columns), rows, is_cut: false })
}

/// The rows closest to the one with this primary key, best first and without the row itself. A score column comes
/// first.
///
/// shortcut: an HNSW index finds at most `hnsw.ef_search` rows, 40 by default, upgrade by raising it for the query
/// when people ask for more.
pub async fn nearest_rows(
    server: &Postgres,
    table: &Table,
    key: &[String],
    vector: &Column,
    distance: Distance,
    max_rows: usize,
) -> Result<QueryResult> {
    let schema = pgvector_schema(vector)
        .with_context(|| said!("%{vector} is not a vector column", vector = vector.name))?;
    if table.key.is_empty() || table.key.len() != key.len() {
        bail!(said!("Similar rows need a table with a primary key"));
    }
    let from =
        format!("{}.{}", quote_identifier(&table.relation.schema), quote_identifier(&table.relation.name));
    let column = format!("t.{}", quote_identifier(&vector.name));
    let is_the_row = is_row_with_key(table, key);

    // Comparing with a missing row or an empty vector would order nothing and still return rows.
    let found = server.run(&format!("SELECT {column}::text FROM {from} AS t WHERE {is_the_row}"), 1).await?;
    let row = found.rows.into_iter().next().context(said!("This row no longer exists"))?;
    let target = row.into_iter().flatten().next().context(said!("This row has no vector to compare"))?;

    let target = format!("{}::{}", quote_literal(&target), vector.data_type);
    let score = format!("{column} OPERATOR({schema}{}) {target}", distance.operator());
    let cells = table
        .columns
        .iter()
        .map(|column| format!("left(t.{}::text, {})", quote_identifier(&column.name), MAX_CELL_CHARS + 1));
    let selected = std::iter::once(score.clone()).chain(cells).collect::<Vec<_>>().join(", ");
    let statement = format!(
        "SELECT {selected} FROM {from} AS t
         WHERE {column} IS NOT NULL AND NOT ({is_the_row}) ORDER BY {score} LIMIT {max_rows}"
    );
    let nearest = server.run(&statement, max_rows).await?;
    Ok(QueryResult { columns: with_score(distance.operator(), table.columns.clone()), ..nearest })
}

fn is_row_with_key(table: &Table, key: &[String]) -> String {
    let parts = table.key.iter().zip(key).map(|(column, value)| {
        format!("t.{} = {}::{}", quote_identifier(&column.name), quote_literal(value), column.data_type)
    });
    parts.collect::<Vec<_>>().join(" AND ")
}

fn with_score(data_type: &str, columns: Vec<Column>) -> Vec<Column> {
    let score = Column { name: "score".into(), data_type: data_type.into(), is_numeric: true };
    std::iter::once(score).chain(columns).collect()
}

/// The schema of the pgvector type with its dot, which PostgreSQL only names when it is not on the search path.
/// None when the column is not one of pgvector's types.
fn pgvector_schema(column: &Column) -> Option<&str> {
    if column.data_type.ends_with("[]") {
        return None;
    }
    let end_of_name = column.data_type.find('(').unwrap_or(column.data_type.len());
    let name = &column.data_type[..end_of_name];
    let start_of_type = name.rfind('.').map_or(0, |dot| dot + 1);
    let (schema, type_name) = name.split_at(start_of_type);
    matches!(type_name, "vector" | "halfvec" | "sparsevec").then_some(schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_pgvector_types_in_any_schema() {
        let schema_of = |data_type: &str| {
            let column = Column { name: "v".into(), data_type: data_type.into(), is_numeric: false };
            pgvector_schema(&column).map(str::to_owned)
        };
        assert_eq!(schema_of("vector(3)").as_deref(), Some(""));
        assert_eq!(schema_of("halfvec").as_deref(), Some(""));
        assert_eq!(schema_of("\"my.ext\".vector(3)").as_deref(), Some("\"my.ext\"."));
        assert_eq!(schema_of("tsvector"), None);
        assert_eq!(schema_of("vector(3)[]"), None);
    }
}
