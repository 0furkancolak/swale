//! How a collection compares its points, and how much of it is indexed.

use anyhow::Result;
use serde_json::Value;

use super::Qdrant;
use crate::db::{
    Relation,
    details::{Fact, Facts, IndexDetails, Quantity, Structure},
};

impl Qdrant {
    pub async fn facts(&self) -> Result<Facts> {
        let answer = self.send(self.client.get(self.base.clone())).await?;
        Ok(Facts { version: answer["version"].as_str().map(str::to_owned), ..Facts::default() })
    }

    /// Without the fields, which are the same as the columns of the points.
    pub async fn structure(&self, relation: &Relation) -> Result<Structure> {
        let details = self.collection(&relation.name).await?;
        let indexes = details["payload_schema"].as_object().into_iter().flatten().map(|(field, index)| {
            let kind = index["data_type"].as_str().unwrap_or("unknown");
            let points = index["points"].as_u64().unwrap_or_default();
            IndexDetails {
                name: field.clone(),
                definition: tr!("%{kind}, %{points} points", kind, points),
                bytes: None,
                uses: None,
            }
        });
        Ok(Structure { facts: facts_of(&details), indexes: indexes.collect(), ..Structure::default() })
    }
}

fn facts_of(details: &Value) -> Vec<Fact> {
    let mut facts = Vec::new();
    let vectors = &details["config"]["params"]["vectors"];
    if vectors["size"].is_number() {
        facts.push(Fact { name: tr!("Vector"), value: Quantity::Text(describe_vector(vectors)) });
    } else {
        for (name, vector) in vectors.as_object().into_iter().flatten() {
            let text = format!("{name}: {}", describe_vector(vector));
            facts.push(Fact { name: tr!("Vector"), value: Quantity::Text(text) });
        }
    }
    // Green, yellow and red are the server's words for these.
    let state = match details["status"].as_str() {
        Some("green") => tr!("Up to date"),
        Some("yellow") => tr!("Being built"),
        Some("grey") => tr!("Waiting for the next change"),
        Some("red") => tr!("Failed, see the log of the server"),
        _ => tr!("Unknown"),
    };
    facts.push(Fact { name: tr!("Index"), value: Quantity::Text(state.to_owned()) });
    let counts = [
        (tr!("Points"), "points_count"),
        (tr!("Indexed vectors"), "indexed_vectors_count"),
        (tr!("Segments"), "segments_count"),
    ];
    let counts = counts
        .into_iter()
        .filter_map(|(name, field)| Some(Fact { name, value: Quantity::Count(details[field].as_u64()?) }));
    facts.extend(counts);
    facts
}

/// Such as "1536 numbers, compared by Cosine".
fn describe_vector(vector: &Value) -> String {
    let distance = vector["distance"].as_str().map_or_else(|| tr!("an unknown distance"), str::to_owned);
    tr!("%{vector} numbers, compared by %{distance}", vector = vector["size"], distance)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn names_each_vector_with_its_size_and_distance() {
        let details = json!({
            "status": "green",
            "points_count": 3,
            "config": { "params": { "vectors": { "title": { "size": 4, "distance": "Dot" } } } },
        });
        let texts: Vec<Quantity> = facts_of(&details).into_iter().map(|fact| fact.value).collect();
        assert_eq!(
            texts,
            [
                Quantity::Text("title: 4 numbers, compared by Dot".into()),
                Quantity::Text("Up to date".into()),
                Quantity::Count(3)
            ]
        );
    }
}
