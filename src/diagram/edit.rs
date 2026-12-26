//! What a click on the diagram adds to the text. Everything else in the text stays as the person wrote it.

use super::{
    dbml::{Reading, write_relation},
    model::{Name, Relation},
};

/// A table with only a key, under a name that is still free. Returns the new text and the name.
pub fn add_table(source: &str, reading: &Reading) -> (String, Name) {
    let is_free = |name: &str| reading.design.table(&Name::plain(name)).is_none();
    let numbered = (1..).map(|number| format!("table_{number}"));
    let name = numbered.into_iter().find(|name| is_free(name)).expect("numbers do not run out");
    let table = format!("Table {name} {{\n  id bigint [pk, increment]\n}}");
    (with_block(source, &table), Name::plain(&name))
}

/// A column under the last one. `table` is a position in the design.
pub fn add_column(source: &str, reading: &Reading, table: usize) -> String {
    let written = &reading.design.tables[table];
    let numbered = (1..).map(|number| format!("column_{number}"));
    let name = numbered.into_iter().find(|name| written.column(name).is_none());
    let name = name.expect("numbers do not run out");
    let (before, after) = source.split_at(reading.places[table].columns_end);
    if after.starts_with(['\n', '\r']) {
        return format!("{before}\n  {name} text{after}");
    }
    // A table written on one line has its brace right here.
    format!("{before}\n  {name} text\n{}", after.trim_start())
}

pub fn add_relation(source: &str, relation: &Relation) -> String {
    with_block(source, &write_relation(relation))
}

fn with_block(source: &str, block: &str) -> String {
    let written = source.trim_end();
    if written.is_empty() { format!("{block}\n") } else { format!("{written}\n\n{block}\n") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::{
        dbml::read,
        model::{End, RelationKind},
    };

    #[test]
    fn adds_to_the_text_and_keeps_the_rest() {
        let source = "// mine\nTable table_1 {\n  id int // key\n\n  Note: 'x'\n}\nTable b { id int }";
        let with_column = add_column(source, &read(source).unwrap(), 0);
        assert!(with_column.starts_with("// mine\nTable table_1 {\n  id int // key\n  column_1 text\n\n"));
        let with_both = add_column(&with_column, &read(&with_column).unwrap(), 1);
        assert!(with_both.ends_with("Table b { id int\n  column_1 text\n}"), "{with_both}");

        let (text, name) = add_table(&with_both, &read(&with_both).unwrap());
        assert_eq!(name, Name::plain("table_2"));
        let end = |table: &str, column: &str| End {
            table: Name::plain(table),
            columns: vec![column.into()],
            is_optional: false,
        };
        let relation = Relation {
            name: None,
            from: end("b", "id"),
            to: end("table_2", "id"),
            kind: RelationKind::ManyToOne,
            on_delete: None,
            on_update: None,
            color: None,
            note: None,
            is_inactive: false,
        };
        let text = add_relation(&text, &relation);
        assert!(text.ends_with("\n\nRef: b.id > table_2.id\n"));
        assert_eq!(read(&text).unwrap().design.relations, [relation]);
        assert_eq!(add_table("", &read("").unwrap()).0, "Table table_1 {\n  id bigint [pk, increment]\n}\n");
    }
}
