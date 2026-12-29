//! What a collection holds, learned from some of its documents, because nothing declares it.

use std::collections::HashMap;

use anyhow::Result;
use bson::{Bson, Document, doc};

use super::{ID, MongoDb, type_name};
use crate::db::{
    Relation, RelationKind,
    details::{ColumnDetails, Fact, IndexDetails, Quantity, Structure},
};

const SAMPLED_DOCUMENTS: i32 = 200;
/// Deeper fields are seen in the documents themselves.
const MAX_DEPTH: usize = 3;
/// Some collections use values as field names, and every document brings new ones.
const MAX_FIELDS: usize = 300;

impl MongoDb {
    pub async fn structure(&self, relation: &Relation) -> Result<Structure> {
        let mut sample = Sample::default();
        let pipeline = vec![doc! { "$sample": { "size": SAMPLED_DOCUMENTS } }];
        self.read(doc! { "aggregate": &relation.name, "pipeline": pipeline }, |document| {
            sample.document_count += 1;
            sample.add_fields("", &document, 1);
            true
        })
        .await?;
        let mut structure = Structure { columns: sample.into_columns(), ..Structure::default() };
        if relation.kind == RelationKind::View {
            return Ok(structure);
        }
        // A login may read documents without being allowed to see these.
        let sizes = self.sizes(&relation.name).await.unwrap_or_default();
        structure.indexes = self.indexes(&relation.name, &sizes).await.unwrap_or_default();
        structure.facts = facts_of(&sizes);
        Ok(structure)
    }

    async fn sizes(&self, collection: &str) -> Result<Document> {
        let mut sizes = Document::new();
        self.read(doc! { "collStats": collection }, |answer| {
            sizes = answer;
            false
        })
        .await?;
        Ok(sizes)
    }

    async fn indexes(&self, collection: &str, sizes: &Document) -> Result<Vec<IndexDetails>> {
        let bytes_of = |name: &str| whole_number(sizes.get_document("indexSizes").ok()?.get(name)?);
        let mut indexes = Vec::new();
        self.read(doc! { "listIndexes": collection }, |index| {
            let name = index.get_str("name").unwrap_or_default().to_owned();
            indexes.push(IndexDetails {
                definition: describe_index(&index),
                bytes: bytes_of(&name),
                name,
                uses: None,
            });
            true
        })
        .await?;
        Ok(indexes)
    }
}

/// Such as "status, placed descending, unique".
fn describe_index(index: &Document) -> String {
    let keys = index.get_document("key").into_iter().flatten().map(|(field, order)| match order {
        Bson::String(kind) => format!("{field} {kind}"),
        order if whole_number(order).is_none() => tr!("%{field} descending", field),
        _ => field.clone(),
    });
    let marks = ["unique", "sparse"].into_iter().filter(|mark| index.get_bool(mark).unwrap_or(false));
    let mut parts: Vec<String> = keys.chain(marks.map(str::to_owned)).collect();
    if let Some(seconds) = index.get("expireAfterSeconds").and_then(whole_number) {
        parts.push(tr!("deletes documents after %{seconds} seconds", seconds));
    }
    if let Ok(filter) = index.get_document("partialFilterExpression") {
        parts.push(tr!("only where %{filter}", filter));
    }
    parts.join(", ")
}

fn facts_of(sizes: &Document) -> Vec<Fact> {
    let fact = |name, field: &str, quantity: fn(u64) -> Quantity| {
        Some(Fact { name, value: quantity(whole_number(sizes.get(field)?)?) })
    };
    let facts = [
        fact(tr!("Documents"), "count", Quantity::Count),
        fact(tr!("Size"), "size", Quantity::Bytes),
        fact(tr!("Compressed on disk"), "storageSize", Quantity::Bytes),
        fact(tr!("Indexes"), "totalIndexSize", Quantity::Bytes),
    ];
    facts.into_iter().flatten().collect()
}

/// None for anything below zero too, which no count or size is. The server picks the type by the size.
fn whole_number(value: &Bson) -> Option<u64> {
    match value {
        Bson::Int32(number) => (*number).try_into().ok(),
        Bson::Int64(number) => (*number).try_into().ok(),
        Bson::Double(number) if *number >= 0. => Some(*number as u64),
        _ => None,
    }
}

#[derive(Default)]
struct Sample {
    document_count: usize,
    /// In the order they appeared, by their path such as "address.city".
    fields: Vec<SeenField>,
    places: HashMap<String, usize>,
}

struct SeenField {
    path: String,
    types: Vec<&'static str>,
    count: usize,
}

impl Sample {
    fn add_fields(&mut self, parent: &str, document: &Document, depth: usize) {
        for (name, value) in document {
            let path = if parent.is_empty() { name.clone() } else { format!("{parent}.{name}") };
            self.add(&path, type_name(value));
            if let Bson::Document(inner) = value
                && depth < MAX_DEPTH
            {
                self.add_fields(&path, inner, depth + 1);
            }
        }
    }

    fn add(&mut self, path: &str, type_name: &'static str) {
        let place = match self.places.get(path) {
            Some(place) => *place,
            None if self.fields.len() == MAX_FIELDS => return,
            None => {
                self.fields.push(SeenField { path: path.to_owned(), types: Vec::new(), count: 0 });
                self.places.insert(path.to_owned(), self.fields.len() - 1);
                self.fields.len() - 1
            }
        };
        let field = &mut self.fields[place];
        field.count += 1;
        if !field.types.contains(&type_name) {
            field.types.push(type_name);
        }
    }

    fn into_columns(self) -> Vec<ColumnDetails> {
        let total = self.document_count;
        let columns = self.fields.into_iter().map(|field| ColumnDetails {
            is_in_key: field.path == ID,
            name: field.path,
            data_type: field.types.join(" | "),
            is_nullable: true,
            default: String::new(),
            comment: if field.count == total {
                tr!("in all %{total} sampled documents", total)
            } else {
                tr!("in %{count} of %{total} sampled documents", count = field.count, total)
            },
        });
        columns.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_counts_nested_fields_and_their_types() {
        let mut sample = Sample::default();
        for document in [doc! { "a": 1, "b": { "c": "x" } }, doc! { "a": "one" }] {
            sample.document_count += 1;
            sample.add_fields("", &document, 1);
        }
        let columns: Vec<_> = sample
            .into_columns()
            .into_iter()
            .map(|column| format!("{} {} {}", column.name, column.data_type, column.comment))
            .collect();
        assert_eq!(
            columns,
            [
                "a int | string in all 2 sampled documents",
                "b object in 1 of 2 sampled documents",
                "b.c string in 1 of 2 sampled documents"
            ]
        );
    }

    #[test]
    fn an_index_reads_as_words() {
        let index = doc! { "key": { "status": 1, "placed": -1, "title": "text" }, "unique": true };
        assert_eq!(describe_index(&index), "status, placed descending, title text, unique");
    }
}
