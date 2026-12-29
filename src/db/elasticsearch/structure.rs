//! The mapping of an index: which fields it knows and how it reads them.

use anyhow::Result;
use serde_json::Value;

use super::Elasticsearch;
use crate::db::{
    Relation,
    details::{ColumnDetails, Fact, Facts, Quantity, Structure},
};

/// An index can define thousands of fields.
const MAX_FIELDS: usize = 1_000;

impl Elasticsearch {
    pub async fn facts(&self) -> Result<Facts> {
        let answer = self.server.get(&[], &[]).await?;
        Ok(Facts { version: answer["version"]["number"].as_str().map(str::to_owned), ..Facts::default() })
    }

    pub async fn structure(&self, relation: &Relation) -> Result<Structure> {
        let answer = self.server.get(&[&relation.name, "_mapping"], &[]).await?;
        let mut columns: Vec<ColumnDetails> = Vec::new();
        // The indices behind a data stream repeat most of each other's fields.
        for index in answer.as_object().into_iter().flatten().map(|(_, index)| index) {
            add_fields("", &index["mappings"]["properties"], &mut columns);
        }
        // A login may read documents without being allowed to see these.
        let sizes = self.server.get(&[&relation.name, "_stats", "docs,store"], &[]).await.unwrap_or_default();
        Ok(Structure { facts: facts_of(&sizes), columns, ..Structure::default() })
    }
}

fn facts_of(sizes: &Value) -> Vec<Fact> {
    let total = &sizes["_all"]["primaries"];
    let facts = [
        (tr!("Documents"), total["docs"]["count"].as_u64().map(Quantity::Count)),
        // A changed document stays as a deleted one until the server tidies up.
        (tr!("Deleted, not yet removed"), total["docs"]["deleted"].as_u64().map(Quantity::Count)),
        (tr!("Size"), total["store"]["size_in_bytes"].as_u64().map(Quantity::Bytes)),
        (tr!("Shards"), sizes["_shards"]["total"].as_u64().map(Quantity::Count)),
    ];
    facts.into_iter().filter_map(|(name, value)| Some(Fact { name, value: value? })).collect()
}

fn add_fields(parent: &str, properties: &Value, columns: &mut Vec<ColumnDetails>) {
    for (name, field) in properties.as_object().into_iter().flatten() {
        let name = if parent.is_empty() { name.clone() } else { format!("{parent}.{name}") };
        if columns.len() == MAX_FIELDS {
            return;
        }
        if columns.iter().all(|column| column.name != name) {
            columns.push(ColumnDetails {
                name: name.clone(),
                // An object has fields instead of a type.
                data_type: field["type"].as_str().unwrap_or("object").to_owned(),
                is_nullable: true,
                is_in_key: false,
                default: String::new(),
                comment: describe_field(field),
            });
        }
        add_fields(&name, &field["properties"], columns);
        // The same text, read in another way, such as "title.keyword".
        add_fields(&name, &field["fields"], columns);
    }
}

fn describe_field(field: &Value) -> String {
    let analyzer = field["analyzer"].as_str().map(|name| tr!("analyzer %{name}", name));
    let format = field["format"].as_str().map(|format| tr!("format %{format}", format));
    let is_hidden = field["index"] == false;
    let parts = [analyzer, format, is_hidden.then(|| tr!("cannot be searched"))];
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lists_nested_fields_and_other_readings_once() {
        let properties = json!({
            "title": { "type": "text", "analyzer": "turkish", "fields": { "keyword": { "type": "keyword" } } },
            "customer": { "properties": { "city": { "type": "keyword", "index": false } } },
        });
        let mut columns = Vec::new();
        add_fields("", &properties, &mut columns);
        add_fields("", &properties, &mut columns);
        let lines: Vec<String> = columns
            .iter()
            .map(|column| format!("{} {} {}", column.name, column.data_type, column.comment))
            .collect();
        assert_eq!(
            lines,
            [
                "title text analyzer turkish",
                "title.keyword keyword ",
                "customer object ",
                "customer.city keyword cannot be searched"
            ]
        );
    }
}
