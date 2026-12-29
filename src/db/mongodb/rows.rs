//! Changing fields of documents, and deleting documents.
//!
//! shortcut: a server on its own has no transactions, so each document is saved by itself. Upgrade to one
//! transaction for all of them when people edit many documents at once on a replica set.

use anyhow::{Context as _, Result, bail};
use bson::{Bson, Document, doc, oid::ObjectId};

use super::{ID, MongoDb, OTHER_FIELDS, describe, read_document, read_value};
use crate::{
    db::{
        Row, Table, ValueLength,
        edit::{self, Access, Change, ColumnRules, EditRules, NewCell, StoredRow},
    },
    settings::time_limit_seconds,
};

/// The types whose text says exactly one value.
const EDITED_TYPES: [&str; 8] = ["string", "int", "long", "double", "decimal", "bool", "date", "objectId"];
const ID_TYPES: [&str; 4] = ["objectId", "string", "int", "long"];

impl MongoDb {
    pub fn access(&self, table: &Table) -> Result<Access> {
        let Some(id) = table.key.first() else {
            return Ok(Access::ReadOnly(tr!(
                "This is a view or a time series. Its documents are changed where they are stored."
            )));
        };
        if !ID_TYPES.contains(&id.data_type.as_str()) {
            return Ok(Access::ReadOnly(tr!(
                "Swale edits documents whose ids all have one of the types %{types}.",
                types = ID_TYPES.join(", ")
            )));
        }
        let rules = table.columns.iter().map(|column| {
            // A dot leads into a nested document, and a dollar starts an operator.
            let is_path = column.name.is_empty() || column.name.contains('.') || column.name.starts_with('$');
            let locked = match (column.name.as_str(), column.data_type.as_str()) {
                (ID, _) => Some(tr!("The id of a document never changes.")),
                (OTHER_FIELDS, _) => Some(tr!("Edit these fields in a program for documents.")),
                _ if is_path => Some(tr!("The server cannot set a field with this name.")),
                (_, data_type) if EDITED_TYPES.contains(&data_type) => None,
                (_, "") => Some(tr!("No document shows which type this field has.")),
                (_, data_type) => Some(tr!("Swale cannot edit a field of the type %{data_type}.", data_type)),
            };
            let choices = match column.data_type.as_str() {
                "bool" => vec!["true".to_owned(), "false".to_owned()],
                _ => Vec::new(),
            };
            ColumnRules { locked, accepts_null: true, choices, ..ColumnRules::default() }
        });
        // A copy would lose the fields that cannot be edited here.
        Ok(Access::Editable(EditRules { columns: rules.collect(), can_add_rows: false }))
    }

    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        let mut document =
            self.document(table, key).await?.context(said!("This document no longer exists"))?;
        let value = read_value(document.remove(&table.columns[column].name).unwrap_or(Bson::Null));
        edit::refuse_too_long(value.as_deref())?;
        Ok(value)
    }

    pub(in crate::db) async fn save(&self, table: &Table, changes: &[Change]) -> Result<Vec<Option<Row>>> {
        // Every document is compared before the first change, so most conflicts are found while nothing is saved.
        let mut compared = Vec::new();
        for change in changes {
            let row = stored_row(change)?;
            let name = edit::name_of(table, change);
            let now = self.document(table, &row.key).await.with_context(|| name.clone())?;
            let now = now.with_context(|| {
                said!("%{name} no longer exists on the server, so nothing was saved", name)
            })?;
            refuse_changed_document(table, change, &now)?;
            compared.push(now);
        }
        let mut stored = Vec::new();
        for (change, before) in changes.iter().zip(&compared) {
            let saved = self.save_document(table, change, before).await;
            saved.with_context(|| {
                let name = edit::name_of(table, change);
                tr!(
                    "%{name}, with %{done} of %{total} changes saved before it",
                    name,
                    done = stored.len(),
                    total = changes.len()
                )
            })?;
            stored.push(None);
        }
        for (change, stored) in changes.iter().zip(&mut stored) {
            if let Change::Update { row, .. } = change {
                let document = self.document(table, &row.key).await?;
                *stored = document.map(|mut document| preview(table, &mut document));
            }
        }
        Ok(stored)
    }

    /// Does nothing when the document is no longer exactly the one that was compared.
    async fn save_document(&self, table: &Table, change: &Change, before: &Document) -> Result<()> {
        let mut command = command(table, change, Some(before))?;
        command.insert("comment", &self.comment);
        command.insert("maxTimeMS", i64::try_from(time_limit_seconds())? * 1_000);
        let answer = self.client.database(&self.database).run_command(command).await.map_err(describe)?;
        // A refused change is part of an answer that counts as a success.
        if let Some(refusal) = answer.get_array("writeErrors").ok().and_then(|errors| errors.first()) {
            let reason = refusal.as_document().and_then(|refusal| refusal.get_str("errmsg").ok());
            bail!("{}", reason.map_or_else(|| tr!("The server refused the change"), str::to_owned));
        }
        if let Ok(problem) = answer.get_document("writeConcernError") {
            bail!(said!(
                "The change was made, but not copied to the other servers: %{reason}",
                reason = problem.get_str("errmsg").unwrap_or_default()
            ));
        }
        if answer.get("n") != Some(&Bson::Int32(1)) {
            bail!(said!("The document was changed on the server meanwhile"));
        }
        Ok(())
    }

    pub(super) async fn document(&self, table: &Table, key: &[String]) -> Result<Option<Document>> {
        let id = id_of(table, key)?;
        // An id of another type can look the same in the grid.
        let same_text = key.first().cloned().unwrap_or_default();
        let mut found = Vec::new();
        let find = doc! {
            "find": &table.relation.name,
            "filter": { ID: { "$in": [id, same_text] } },
            "limit": 2,
        };
        self.read(find, |document| {
            found.push(document);
            true
        })
        .await?;
        if found.len() > 1 {
            bail!(said!("Two documents have ids that look the same, so neither is opened here"));
        }
        Ok(found.pop())
    }
}

/// What `save` sends. It also compares the whole document with the one that was read, in the same step.
pub fn statements(table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    let commands = changes
        .iter()
        .map(|change| Ok(Bson::Document(command(table, change, None)?).into_canonical_extjson().to_string()));
    commands.collect()
}

fn command(table: &Table, change: &Change, before: Option<&Document>) -> Result<Document> {
    let mut filter = doc! { ID: id_of(table, &stored_row(change)?.key)? };
    if let Some(before) = before {
        filter.insert("$expr", doc! { "$eq": ["$$ROOT", { "$literal": before.clone() }] });
    }
    let collection = &table.relation.name;
    let Change::Update { cells, .. } = change else {
        return Ok(doc! { "delete": collection, "deletes": [{ "q": filter, "limit": 1 }] });
    };
    let mut fields = Document::new();
    for cell in cells {
        let column = &table.columns[cell.column];
        let value = match &cell.value {
            Some(text) => parse_value(&column.data_type, text).with_context(|| {
                said!(
                    "%{column} takes a value of the type %{data_type}",
                    column = column.name,
                    data_type = column.data_type
                )
            })?,
            None => Bson::Null,
        };
        fields.insert(&column.name, value);
    }
    Ok(doc! { "update": collection, "updates": [{ "q": filter, "u": { "$set": fields } }] })
}

fn stored_row(change: &Change) -> Result<&StoredRow> {
    match change {
        Change::Update { row, .. } | Change::Delete { row } => Ok(row),
        Change::Insert { .. } => {
            bail!(said!("Swale cannot add documents here. Use insert in the query screen"))
        }
    }
}

fn id_of(table: &Table, key: &[String]) -> Result<Bson> {
    let (Some(column), Some(text)) = (table.key.first(), key.first()) else {
        bail!(said!("This document has no id"));
    };
    parse_value(&column.data_type, text).with_context(|| {
        said!("The id %{text} is not of the type %{data_type}", text, data_type = column.data_type)
    })
}

/// The opposite of `read_value` for the types that can be edited.
fn parse_value(data_type: &str, text: &str) -> Result<Bson> {
    let trimmed = text.trim();
    Ok(match data_type {
        "string" => Bson::String(text.to_owned()),
        "int" => Bson::Int32(trimmed.parse()?),
        "long" => Bson::Int64(trimmed.parse()?),
        "double" => Bson::Double(trimmed.parse()?),
        "decimal" => Bson::Decimal128(trimmed.parse()?),
        "bool" => Bson::Boolean(trimmed.parse()?),
        "date" => Bson::DateTime(bson::DateTime::parse_rfc3339_str(trimmed)?),
        "objectId" => Bson::ObjectId(ObjectId::parse_str(trimmed)?),
        other => bail!(said!("Swale cannot edit a value of the type %{other}", other)),
    })
}

fn preview(table: &Table, document: &mut Document) -> Row {
    read_document(document, &table.columns, ValueLength::Preview.max_chars())
}

fn refuse_changed_document(table: &Table, change: &Change, now: &Document) -> Result<()> {
    let name = edit::name_of(table, change);
    let edited: &[NewCell] = if let Change::Update { cells, .. } = change { cells } else { &[] };
    for cell in edited {
        let column = &table.columns[cell.column];
        let value = now.get(&column.name).unwrap_or(&Bson::Null);
        let type_now = super::type_name(value);
        // Only the first documents decide the type of a column.
        if type_now != "null" && type_now != column.data_type {
            bail!(said!(
                "%{name} has a value of the type %{type_now} in %{column}, so nothing was saved",
                name,
                type_now,
                column = column.name
            ));
        }
        if read_value(value.clone()) != cell.original {
            bail!(said!(
                "%{column} of %{name} was changed on the server meanwhile, so nothing was saved",
                column = column.name,
                name
            ));
        }
    }
    let shown = preview(table, &mut now.clone());
    for (index, column) in table.columns.iter().enumerate() {
        if edited.iter().all(|cell| cell.column != index) && shown[index] != stored_row(change)?.cells[index]
        {
            bail!(said!(
                "%{column} of %{name} was changed on the server meanwhile, so nothing was saved",
                column = column.name,
                name
            ));
        }
    }
    Ok(())
}
