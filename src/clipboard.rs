//! Rows as text for other programs, and rows out of the text that a spreadsheet copies.

use anyhow::{Result, bail};

use crate::{
    db::{Column, Engine, Row, sql::value_for},
    export::{is_json_number, write_csv_line, write_json_object},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowFormat {
    /// What spreadsheets exchange. Without the names, so it can be pasted next to other cells.
    Spreadsheet,
    Csv,
    Json,
    Markdown,
}

pub fn write_rows(format: RowFormat, columns: &[Column], rows: &[Row]) -> Result<String> {
    let mut output = Vec::new();
    match format {
        RowFormat::Spreadsheet => {
            let lines = rows.iter().map(|row| {
                let fields = row.iter().map(|value| spreadsheet_field(value.as_deref().unwrap_or_default()));
                fields.collect::<Vec<_>>().join("\t")
            });
            return Ok(lines.collect::<Vec<_>>().join("\n"));
        }
        RowFormat::Csv => {
            let names: Row = columns.iter().map(|column| Some(column.name.clone())).collect();
            write_csv_line(&mut output, &names)?;
            for row in rows {
                write_csv_line(&mut output, row)?;
            }
        }
        RowFormat::Json => {
            output.extend_from_slice(b"[\n");
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    output.extend_from_slice(b",\n");
                }
                write_json_object(&mut output, columns, row)?;
            }
            output.extend_from_slice(b"\n]\n");
        }
        RowFormat::Markdown => return Ok(markdown_table(columns, rows)),
    }
    Ok(String::from_utf8(output)?)
}

fn spreadsheet_field(value: &str) -> String {
    if value.contains(['\t', '\n', '\r', '"']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn markdown_table(columns: &[Column], rows: &[Row]) -> String {
    let line = |cells: Vec<String>| format!("| {} |\n", cells.join(" | "));
    let cell = |text: &str| {
        // Otherwise a value such as <i> disappears when the table is shown.
        let text = text.replace('\\', "\\\\").replace('|', "\\|").replace('<', "&lt;");
        text.replace("\r\n", "<br>").replace(['\r', '\n'], "<br>")
    };
    let mut table = line(columns.iter().map(|column| cell(&column.name)).collect());
    let rulers = columns.iter().map(|column| if column.is_numeric { "---:" } else { "---" });
    table += &line(rulers.map(str::to_owned).collect());
    for row in rows {
        table += &line(row.iter().map(|value| cell(value.as_deref().unwrap_or("NULL"))).collect());
    }
    table
}

/// The different values in brackets, for `WHERE column IN …`. NULL is left out, because IN never finds it.
pub fn in_list<'a>(engine: Engine, column: &Column, values: impl Iterator<Item = &'a str>) -> String {
    let mut written = Vec::new();
    for value in values {
        let is_number = column.is_numeric && is_json_number(value);
        let literal = if is_number { value.to_owned() } else { value_for(engine, value) };
        if !written.contains(&literal) {
            written.push(literal);
        }
    }
    format!("({})", written.join(", "))
}

/// Fields are separated by tabs. One in quotes can hold tabs, line breaks and doubled quotes.
pub fn read_rows(text: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = read_cells(text)?;
    rows.retain(|row| row.iter().any(|field| !field.is_empty()));
    Ok(rows)
}

/// Every line counts, also an empty one between others.
pub fn read_cells(text: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = vec![vec![String::new()]];
    let mut characters = text.chars().peekable();
    let mut is_quoted = false;
    while let Some(character) = characters.next() {
        let Some(field) = rows.last_mut().and_then(|row| row.last_mut()) else { break };
        match character {
            '"' if is_quoted && characters.peek() == Some(&'"') => {
                field.push('"');
                characters.next();
            }
            '"' if is_quoted => is_quoted = false,
            _ if is_quoted => field.push(character),
            '"' if field.is_empty() => is_quoted = true,
            '\t' => rows.last_mut().into_iter().for_each(|row| row.push(String::new())),
            '\r' if characters.peek() == Some(&'\n') => {}
            '\n' | '\r' => rows.push(vec![String::new()]),
            _ => field.push(character),
        }
    }
    if is_quoted {
        bail!(said!("The copied text starts a quote and does not end it"));
    }
    // A spreadsheet ends its last line too.
    if text.ends_with(['\r', '\n']) {
        rows.pop();
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> [Column; 2] {
        let column =
            |name: &str, is_numeric| Column { name: name.into(), data_type: String::new(), is_numeric };
        [column("id", true), column("a|b", false)]
    }

    fn rows() -> Vec<Row> {
        vec![vec![Some("1".into()), Some("tab\t\"q\"\nline|".into())], vec![Some("2".into()), None]]
    }

    #[test]
    fn every_format_keeps_the_values_apart() {
        let write = |format| write_rows(format, &columns(), &rows()).unwrap();
        assert_eq!(write(RowFormat::Csv), "id,a|b\r\n1,\"tab\t\"\"q\"\"\nline|\"\r\n2,\r\n");
        assert_eq!(
            write(RowFormat::Json),
            "[\n{\"id\":1,\"a|b\":\"tab\\t\\\"q\\\"\\nline|\"},\n{\"id\":2,\"a|b\":null}\n]\n"
        );
        assert_eq!(
            write(RowFormat::Markdown),
            "| id | a\\|b |\n| ---: | --- |\n| 1 | tab\t\"q\"<br>line\\| |\n| 2 | NULL |\n"
        );
        let html = write_rows(RowFormat::Markdown, &columns(), &[vec![None, Some("<i>".into())]]).unwrap();
        assert!(html.ends_with("| NULL | &lt;i> |\n"));
        let copied = write(RowFormat::Spreadsheet);
        assert_eq!(read_rows(&copied).unwrap(), [vec!["1", "tab\t\"q\"\nline|"], vec!["2", ""]]);
    }

    #[test]
    fn reads_what_spreadsheets_copy() {
        assert_eq!(read_rows("a\tb\r\nc 5\" d\t\r\n\r\n").unwrap(), [["a", "b"], ["c 5\" d", ""]]);
        assert!(read_rows("a\t\"open").is_err());
        assert!(read_rows("\n").unwrap().is_empty());
    }

    #[test]
    fn a_list_names_each_value_once() {
        let [id, name] = columns();
        assert_eq!(in_list(Engine::Sqlite, &id, ["7", "7", "8"].into_iter()), "(7, 8)");
        assert_eq!(in_list(Engine::Postgres, &name, ["O'x", "7"].into_iter()), "('O''x', '7')");
    }
}
