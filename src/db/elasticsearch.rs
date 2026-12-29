//! Elasticsearch and OpenSearch, which answer the few requests used here in the same way. Only requests that read
//! are sent, except in `run_and_change`, and nothing such as a scroll stays open on the server.

mod structure;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;

use super::{
    Column, Engine, KeyColumn, Page, Position, QueryResult, Relation, RelationKind, Row, Selection, Table,
    ValueLength,
    document::Node,
    edit::Changed,
    http_json::{AnswerTooLarge, JsonServer, Login, TypedRequest, cell_text, column, common_fields, rows_of},
};
use crate::{guard, settings::page_rows};

const MAX_FIELD_COLUMNS: usize = 30;

// A field can have any name, so the data type says what these two columns show.
const ID: &str = "document id";
const SOURCE: &str = "whole document";
const UNMAPPED: &str = "not indexed";

pub struct Elasticsearch {
    server: JsonServer,
}

/// Where the next page starts. Every change gives a document the next number of its shard, so documents of different
/// shards can share one. Unlike a scroll this never expires, and a page can be read twice.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Cursor {
    sequence_number: u64,
    /// The documents with that number that were already shown.
    shown_ids: Vec<String>,
}

struct Hits {
    hits: Vec<Hit>,
    has_more: bool,
}

struct Hit {
    id: String,
    sequence_number: u64,
    source: Value,
}

impl Elasticsearch {
    /// With a user name the password is that user's, without one it is an API key.
    pub async fn connect(url: &str, password: Option<&str>) -> Result<Self> {
        let url = Url::parse(url).context(said!("This is not a valid connection URL"))?;
        let login = match Login::user_and_password(&url, password) {
            None => Login::Nobody,
            Some((user, api_key)) if user.is_empty() => {
                Login::Header("authorization", format!("ApiKey {api_key}"))
            }
            Some((name, password)) => Login::User { name, password },
        };
        let server =
            Self { server: JsonServer::new(&url, Engine::Elasticsearch.default_port(), login, read_error)? };
        server.relations().await?;
        Ok(server)
    }

    /// Every request stands on its own, so there is nothing to reconnect.
    pub fn is_closed(&self) -> bool {
        false
    }

    pub async fn current_database(&self) -> Result<String> {
        Ok(String::new())
    }

    pub async fn databases(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Open indices and data streams, without the ones the server keeps for itself.
    pub async fn relations(&self) -> Result<Vec<Relation>> {
        let found = self.server.get(&["_resolve", "index", "*"], &[]).await?;
        let (Some(indices), Some(streams)) = (found["indices"].as_array(), found["data_streams"].as_array())
        else {
            bail!(said!("This is not an Elasticsearch or OpenSearch server"));
        };
        // A login may be allowed to read indices but not to see statistics.
        let options = [("format", "json"), ("h", "index,docs.count")];
        let counts = self.server.get(&["_cat", "indices"], &options).await.unwrap_or_default();
        let count_of = |name: &str| {
            let counted = counts.as_array()?.iter().find(|index| index["index"] == name)?;
            counted["docs.count"].as_str()?.parse().ok()
        };
        let names = indices.iter().chain(streams).filter_map(|found| found["name"].as_str());
        let mut relations: Vec<Relation> = names
            .filter(|name| !name.starts_with('.'))
            .map(|name| Relation {
                id: name.into(),
                schema: String::new(),
                name: name.into(),
                kind: RelationKind::Collection,
                estimated_rows: count_of(name),
            })
            .collect();
        relations.sort_by(|one, other| one.name.cmp(&other.name));
        Ok(relations)
    }

    /// An index can define thousands of fields, so the first page decides which ones get a column.
    pub async fn open_table(&self, relation: Relation) -> Result<Table> {
        let first_page = self.hits(&relation.name, &json!({"match_all": {}}), &Cursor::default()).await?;
        let mut fields = Vec::new();
        for hit in &first_page.hits {
            collect_fields("", &hit.source, &mut fields);
        }
        let fields = common_fields(fields.into_iter(), MAX_FIELD_COLUMNS);
        let types = self.field_types(&relation.name, &fields).await?;

        let mut columns = vec![column("_id", ID)];
        columns.extend(fields.into_iter().map(|(name, is_numeric)| Column {
            data_type: field_type(&types, &name),
            is_numeric,
            name,
        }));
        columns.push(column("_source", SOURCE));
        let key = vec![KeyColumn { name: "_id".into(), data_type: ID.into() }];
        Ok(Table { relation, columns, key })
    }

    pub async fn page(&self, table: &Table, selection: &Selection, position: &Position) -> Result<Page> {
        let cursor = match position {
            Position::Start => Cursor::default(),
            Position::Cursor(cursor) => {
                serde_json::from_str(cursor).context(said!("This page no longer exists"))?
            }
            _ => bail!(said!("Pages of an index start from a cursor")),
        };
        let found = self.hits(&table.relation.name, &parse_filter(&selection.filter)?, &cursor).await?;
        let next = if found.has_more { next_cursor(cursor, &found.hits) } else { None };
        let next = next.map(|next| serde_json::to_string(&next)).transpose()?.map(Position::Cursor);
        Ok(Page {
            rows: found
                .hits
                .iter()
                .map(|hit| read_row(&table.columns, hit, selection.value_length))
                .collect(),
            next,
        })
    }

    /// Accepts the requests that `guard` knows to read, both `GET <path>` and `POST`, with an optional JSON body.
    pub async fn run(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        guard::refuse_writes(Engine::Elasticsearch, statement)?;
        self.send(statement, max_rows).await
    }

    /// Sends what a person approved. Nothing can take it back.
    pub(in crate::db) async fn run_and_change(&self, statement: &str, max_rows: usize) -> Result<Changed> {
        Ok(Changed { result: self.send(statement, max_rows).await?, affected_rows: None })
    }

    async fn send(&self, statement: &str, max_rows: usize) -> Result<QueryResult> {
        let answer = self.server.send_typed(TypedRequest::parse(statement)?).await?;
        Ok(rows_of(answer_items(answer), max_rows))
    }

    /// The server stops a search when its client hangs up.
    pub async fn cancel(&self) -> Result<()> {
        self.server.cancel();
        Ok(())
    }

    /// The next documents in the order they were last changed. Large documents come in smaller pages.
    async fn hits(&self, index: &str, query: &Value, cursor: &Cursor) -> Result<Hits> {
        let mut max_hits = page_rows();
        loop {
            let request = search_request(query, cursor, max_hits);
            // Without this the rows of a broken shard would be missing without a word.
            let options = [("allow_partial_search_results", "false")];
            match self.server.post(&[index, "_search"], &options, &request).await {
                Err(error) if error.is::<AnswerTooLarge>() && max_hits > 1 => {
                    max_hits = max_hits.div_ceil(10)
                }
                answer => {
                    let hits = read_hits(answer?)?;
                    return Ok(Hits { has_more: hits.len() == max_hits, hits });
                }
            }
        }
    }

    /// A search instead of a request for the id, because a data stream only knows searches.
    pub async fn document_tree(&self, table: &Table, key: &[String]) -> Result<Node> {
        let request = json!({"size": 1, "query": {"ids": {"values": key}}});
        let mut answer = self.server.post(&[&table.relation.name, "_search"], &[], &request).await?;
        match answer["hits"]["hits"][0]["_source"].take() {
            Value::Null => {
                bail!(said!("This document no longer exists, or its index does not keep documents"))
            }
            source => Ok(Node::of_json(source)),
        }
    }

    async fn field_types(&self, index: &str, fields: &[(String, bool)]) -> Result<Value> {
        if fields.is_empty() {
            return Ok(Value::Null);
        }
        let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
        let options = [("fields", names.join(","))];
        let options = options.each_ref().map(|(name, value)| (*name, value.as_str()));
        let mut answer = self.server.get(&[index, "_field_caps"], &options).await?;
        Ok(answer["fields"].take())
    }
}

fn search_request(query: &Value, cursor: &Cursor, max_hits: usize) -> Value {
    json!({
        "size": max_hits,
        "track_total_hits": false,
        "sort": [{"_seq_no": "asc"}],
        "query": {"bool": {
            "filter": [query, {"range": {"_seq_no": {"gte": cursor.sequence_number}}}],
            "must_not": {"ids": {"values": cursor.shown_ids}},
        }},
    })
}

fn read_hits(mut answer: Value) -> Result<Vec<Hit>> {
    let Value::Array(hits) = answer["hits"]["hits"].take() else {
        bail!(said!("The server did not list any documents"))
    };
    let hits = hits.into_iter().map(|mut hit| {
        Ok(Hit {
            id: hit["_id"].as_str().context(said!("A document has no id"))?.to_owned(),
            sequence_number: hit["sort"][0].as_u64().context(said!("A document has no sequence number"))?,
            source: hit["_source"].take(),
        })
    });
    hits.collect()
}

fn next_cursor(current: Cursor, hits: &[Hit]) -> Option<Cursor> {
    let sequence_number = hits.last()?.sequence_number;
    let mut shown_ids =
        if sequence_number == current.sequence_number { current.shown_ids } else { Vec::new() };
    let last_ones = hits.iter().rev().take_while(|hit| hit.sequence_number == sequence_number);
    shown_ids.extend(last_ones.map(|hit| hit.id.clone()));
    Some(Cursor { sequence_number, shown_ids })
}

/// Lists the values of a document as "customer.city", the way the server names its fields.
fn collect_fields<'a>(prefix: &str, value: &'a Value, fields: &mut Vec<(String, &'a Value)>) {
    match value {
        Value::Object(inner) => {
            for (name, value) in inner {
                let name = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
                collect_fields(&name, value, fields);
            }
        }
        value if !prefix.is_empty() => fields.push((prefix.to_owned(), value)),
        _ => {}
    }
}

/// A document may write "customer.city" as one name or as an object inside another.
fn find_field<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some(found) = value.get(path) {
        return Some(found);
    }
    path.match_indices('.').find_map(|(dot, _)| find_field(value.get(&path[..dot])?, &path[dot + 1..]))
}

/// Names more than one type when the indices of a data stream disagree.
fn field_type(types: &Value, field: &str) -> String {
    let names: Vec<&str> =
        types[field].as_object().into_iter().flatten().map(|(name, _)| name.as_str()).collect();
    if names.is_empty() { UNMAPPED.into() } else { names.join(" or ") }
}

fn read_row(columns: &[Column], hit: &Hit, value_length: ValueLength) -> Row {
    let cells = columns.iter().map(|column| match column.data_type.as_str() {
        ID => Some(hit.id.clone()),
        SOURCE => cell_text(&hit.source),
        _ => find_field(&hit.source, &column.name).and_then(cell_text),
    });
    cells.map(|text| text.map(|text| value_length.cut(text))).collect()
}

/// A search like `status:paid AND total:>100`, or a query in the server's JSON.
fn parse_filter(filter: &str) -> Result<Value> {
    let filter = filter.trim();
    if filter.is_empty() {
        return Ok(json!({"match_all": {}}));
    }
    if !filter.starts_with('{') {
        return Ok(json!({"query_string": {"query": filter}}));
    }
    let mut query: Map<String, Value> =
        serde_json::from_str(filter).context(said!("The filter is not valid JSON"))?;
    // People copy whole search bodies.
    Ok(query.remove("query").unwrap_or(Value::Object(query)))
}

/// The documents, or else what the search calculated, or else the answer as it is.
fn answer_items(mut answer: Value) -> Vec<Value> {
    if let Value::Array(items) = answer {
        return items;
    }
    let Value::Array(hits) = answer["hits"]["hits"].take() else { return vec![answer] };
    match answer["aggregations"].take() {
        Value::Null => hits,
        aggregations if hits.is_empty() => vec![aggregations],
        _ => hits,
    }
}

fn read_error(answer: &Value) -> Option<String> {
    let error = &answer["error"];
    // The first root cause is more precise than "all shards failed".
    let reasons = [&error["root_cause"][0]["reason"], &error["reason"], error];
    reasons.into_iter().find_map(Value::as_str).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_fields_however_they_are_nested() {
        let document = json!({"a": {"b.c": 1, "d": [2]}, "e.f": {"g": 3}});
        let mut fields = Vec::new();
        collect_fields("", &document, &mut fields);
        assert_eq!(fields.len(), 3);
        for (name, value) in fields {
            assert_eq!(find_field(&document, &name), Some(value), "{name}");
        }
    }
}
