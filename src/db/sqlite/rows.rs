//! Changing the rows of a table.

use anyhow::{Context as _, Result, bail};
use rusqlite::Connection;

use super::{
    Sqlite, cell, changing::Changing, describe, is_numeric, quote_identifier, quote_literal, read_statements,
    text,
};
use crate::db::{
    Column, Engine, KeyColumn, RelationKind, Table,
    edit::{self, Access, Change, ColumnRules, Dialect, EditRules, Exact},
};

/// The file that was opened. The others were attached by a statement, and a change has a connection without them.
const OPENED_FILE: &str = "main";

impl Sqlite {
    pub async fn access(&self, table: &Table) -> Result<Access> {
        let read_only = |reason: &str| Ok(Access::ReadOnly(reason.into()));
        if table.relation.kind != RelationKind::Table {
            return read_only(&tr!("This is a view. Its rows are changed where they are stored."));
        }
        if table.relation.schema != OPENED_FILE {
            return read_only(&tr!(
                "This table is not in the file you opened. Open its own file to edit it."
            ));
        }
        let schema = quote_literal(&table.relation.schema);
        let name = quote_literal(&table.relation.name);
        let found = self
            .rows(format!("SELECT type FROM pragma_table_list WHERE schema = {schema} AND name = {name}"))
            .await?;
        if text(found.first().context(said!("This table no longer exists"))?, 0)? != "table" {
            return read_only(&tr!("The rows of a virtual table are kept by the extension that made it."));
        }
        if table.key.is_empty() {
            return read_only(&tr!(
                "This table has no primary key, so nothing names a single row. Add one to edit it."
            ));
        }
        if table.key.iter().any(|column| keeps_any_type(&column.data_type)) {
            return read_only(&tr!(
                "The key has no type, so the number 7 and the text 7 would look the same here."
            ));
        }
        let rows = self
            .rows(format!(
                "SELECT name, hidden, \"notnull\", dflt_value IS NOT NULL, pk FROM pragma_table_xinfo({name}, {schema})"
            ))
            .await?;
        let rules = table.columns.iter().map(|column| {
            let row = rows.iter().find(|row| row.first() == Some(&Some(column.name.clone())));
            let row =
                row.with_context(|| said!("The column %{column} no longer exists", column = column.name))?;
            let is_generated = text(row, 1)? != "0";
            let is_key = text(row, 4)? != "0";
            // SQLite numbers the rows itself when this is the whole key.
            let is_row_number =
                is_key && table.key.len() == 1 && column.data_type.eq_ignore_ascii_case("INTEGER");
            Ok(ColumnRules {
                locked: is_generated.then(|| tr!("The database calculates this column.")),
                // SQLite accepts NULL in most keys, but then nothing names the row any more.
                accepts_null: text(row, 2)? == "0" && !is_key,
                has_default: text(row, 3)? == "1" || is_generated || is_row_number,
                is_preview: false,
                choices: Vec::new(),
            })
        });
        Ok(Access::Editable(EditRules { columns: rules.collect::<Result<_>>()?, can_add_rows: true }))
    }

    pub async fn whole_value(&self, table: &Table, key: &[String], column: usize) -> Result<Option<String>> {
        edit::read_whole_value(self.rows(edit::whole_value_statement(&SqliteSql, table, key, column)?).await?)
    }

    /// A second connection that may write, for one approved change.
    pub(in crate::db) async fn changing_session(&self) -> Result<Changing> {
        Changing::open(self.path.clone(), self.interrupt_change.clone()).await
    }
}

pub fn statements(table: &Table, changes: &[Change]) -> Result<Vec<String>> {
    edit::statements(&SqliteSql, table, changes)
}

pub(super) struct SqliteSql;

impl Dialect for SqliteSql {
    fn engine(&self) -> Engine {
        Engine::Sqlite
    }

    fn identifier(&self, name: &str) -> String {
        quote_identifier(name)
    }

    /// SQLite turns the text into a number where the column has a type for numbers.
    fn literal(&self, column: &Column, value: &str) -> Result<String> {
        let data_type = &column.data_type;
        if is_numeric(data_type) && !value.trim().parse().is_ok_and(f64::is_finite) {
            // SQLite would store the text without a word.
            bail!(said!("%{column} takes a number", column = column.name));
        }
        if keeps_any_type(data_type) && is_plain_number(value) {
            return Ok(value.to_owned());
        }
        Ok(text_or_bytes(data_type, value))
    }

    fn key_literal(&self, column: &KeyColumn, value: &str) -> Result<String> {
        Ok(text_or_bytes(&column.data_type, value))
    }

    fn cell(&self, column: &Column, max_chars: Option<usize>) -> String {
        cell(column, max_chars)
    }

    fn default_row(&self) -> &'static str {
        "DEFAULT VALUES"
    }

    fn hold_rows(&self) -> &'static str {
        ""
    }

    /// Any column can hold any kind of value, so each value says its own.
    fn exact(&self, _: &str) -> Option<Exact> {
        Some(Exact::Literal)
    }

    fn exact_cell(&self, column: &str, _: Exact) -> String {
        let name = format!("t.{}", quote_identifier(column));
        // `quote` stops at a zero character.
        format!(
            "CASE WHEN {name} IS NULL THEN NULL
                  WHEN typeof({name}) = 'text' AND instr({name}, char(0)) > 0
                  THEN 'CAST(x''' || hex({name}) || ''' AS TEXT)' ELSE quote({name}) END"
        )
    }

    fn exact_size(&self, column: &str, _: Exact) -> String {
        let name = format!("t.{}", quote_identifier(column));
        format!(
            "CASE typeof({name}) WHEN 'blob' THEN 2 * length({name}) WHEN 'text' THEN 4 * length({name}) ELSE 20 END"
        )
    }

    fn exact_literal(&self, _: Exact, value: &str) -> Result<String> {
        Ok(value.to_owned())
    }
}

/// Any value stays as it is in such a column, so its text has to say what it is.
fn keeps_any_type(data_type: &str) -> bool {
    data_type.is_empty() || data_type.eq_ignore_ascii_case("ANY")
}

fn may_hold_bytes(data_type: &str) -> bool {
    keeps_any_type(data_type) || data_type.to_ascii_uppercase().contains("BLOB")
}

/// Whether the text is exactly how a number is written, so `007` and `1.10` stay text.
fn is_plain_number(value: &str) -> bool {
    value.parse().is_ok_and(|number: i64| number.to_string() == value)
        || value.parse().is_ok_and(|number: f64| number.is_finite() && format!("{number:?}") == value)
}

fn text_or_bytes(data_type: &str, value: &str) -> String {
    let digits = value.strip_prefix("0x").filter(|digits| {
        digits.len().is_multiple_of(2) && digits.chars().all(|digit| digit.is_ascii_hexdigit())
    });
    match digits {
        Some(digits) if may_hold_bytes(data_type) => format!("X'{digits}'"),
        _ => quote_literal(value),
    }
}

/// Any column can hold bytes, which look like the text `0x…` in the grid and would become that text.
pub(super) fn refuse_bytes_as_text(
    connection: &Connection,
    table: &Table,
    key: &[String],
    column: &Column,
) -> Result<()> {
    if may_hold_bytes(&column.data_type) {
        return Ok(());
    }
    let statement = format!(
        "SELECT typeof({}) FROM {} WHERE {}",
        quote_identifier(&column.name),
        edit::table_name(&SqliteSql, table),
        edit::key_condition(&SqliteSql, table, key)?
    );
    let found = read_statements(connection, &statement, 1).map_err(describe)?;
    if found.rows.first().is_some_and(|row| row[0].as_deref() == Some("blob")) {
        bail!(said!(
            "%{column} holds bytes in this row, although its type is %{data_type}",
            column = column.name,
            data_type = column.data_type
        ));
    }
    Ok(())
}
