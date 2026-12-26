use super::*;
use crate::diagram::model::*;

/// Every part of the language that Swale understands, as dbdiagram.io writes it.
const SHOP: &str = r#"---
theme: dark
---
// The shop
Project shop {
  database_type: 'PostgreSQL'
  Note: '''
    # Shop
      It\'s small
  '''
}

/* Enums
   first */
Enum orders_status as S {
  created [note: 'Waiting']
  running
  "Not Yet Set"
}

TablePartial stamped [headerColor: #ff0000] {
  id int [pk, not null]
  created_at timestamp [default: `now()`]
  note text
}

Table core.users as U [headercolor: #3498DB, owner: "me"] {
  id integer [primary key, increment] // the key
  name "character varying(80)" [not null, unique, default: 'O\'Brien', note: 'Full name']
  balance decimal(10, 2) [default: -1.50, check: `balance > -5`]
  tags text[]
  "note" text

  Note: 'People'
  indexes {
    (name, balance [desc]) [name: 'by_name', type: hash]
    `lower(name)` [unique, note: 'Any case']
  }
  checks {
    `balance < 100` [name: 'not_rich']
  }
}

table orders {
  ~stamped
  id bigint [pk]
  user_id int [not null, ref: > U.id]
  status S [default: S.created]
  records {
    1, 2, 'x', `now()`
  }
}

Table profiles { user_id int [pk, ref: - core.users.id] }
Table lines {
  order_id bigint
  number int
  indexes { (order_id, number) [pk] }
}
Table line_notes {
  order_id bigint
  number int
}

Ref line_order: orders.id < lines.order_id [delete: cascade, update: no action]
Ref {
  line_notes.(order_id, number) >? lines.(order_id, number) [inactive]
}
TableGroup sales [color: #abc] {
  orders
  U
}
Note sticky { 'Remember' }
DiagramView all { Tables { * } }
"#;

fn message_of(source: &str) -> String {
    read(source).unwrap_err().to_string()
}

#[test]
fn reads_what_dbdiagram_writes() {
    let reading = read(SHOP).unwrap();
    let design = &reading.design;
    assert_eq!(design.note.as_deref(), Some("# Shop\n  It's small"));
    let names: Vec<_> = design.tables.iter().map(|table| table.name.to_string()).collect();
    assert_eq!(names, ["core.users", "orders", "profiles", "lines", "line_notes"]);

    let users = &design.tables[0];
    assert_eq!(users.primary_key, ["id"]);
    assert!(users.column("id").unwrap().is_required && users.column("id").unwrap().increments);
    let name = users.column("name").unwrap();
    assert_eq!(name.data_type, "character varying(80)");
    assert_eq!(name.default, Some(DefaultValue::Text("O'Brien".into())));
    assert!(users.is_unique("name") && users.is_unique("id") && !users.is_unique("balance"));
    let balance = users.column("balance").unwrap();
    assert_eq!(balance.data_type, "decimal(10, 2)");
    assert_eq!(balance.default, Some(DefaultValue::Literal("-1.50".into())));
    assert_eq!(users.column("tags").unwrap().data_type, "text[]");
    assert_eq!(users.indexes.len(), 3);
    assert_eq!(users.checks.len(), 2);

    let orders = &design.tables[1];
    let columns: Vec<_> = orders.columns.iter().map(|column| column.name.as_str()).collect();
    assert_eq!(columns, ["id", "created_at", "note", "user_id", "status"]);
    // The table's own column wins over the one of the partial.
    assert_eq!(orders.column("id").unwrap().data_type, "bigint");
    assert_eq!(orders.color.as_deref(), Some("#ff0000"));
    assert_eq!(orders.column("status").unwrap().data_type, "orders_status");
    assert_eq!(orders.column("status").unwrap().default, Some(DefaultValue::Text("created".into())));

    let ends: Vec<_> = design
        .relations
        .iter()
        .map(|relation| format!("{} {:?} {}", relation.from.table, relation.kind, relation.to.table))
        .collect();
    assert_eq!(
        ends,
        [
            "lines ManyToOne orders",
            "line_notes ManyToOne lines",
            "orders ManyToOne core.users",
            "profiles OneToOne core.users"
        ]
    );
    assert_eq!(design.relations[0].on_delete, Some(Action::Cascade));
    assert!(design.relations[1].is_inactive && design.relations[1].to.is_optional);
    assert_eq!(design.groups[0].tables, [Name::plain("orders"), Name::new("core", "users")]);
    let notices: Vec<_> = reading.notices.iter().map(Problem::to_string).collect();
    assert_eq!(notices.len(), 4, "{notices:?}");
}

#[test]
fn what_is_written_reads_back_the_same() {
    let design = read(SHOP).unwrap().design;
    let text = write(&design);
    let mut again = read(&text).unwrap_or_else(|problem| panic!("{problem}\n{text}")).design;
    // A name in short form is only a way to write it, and unique columns move to the front.
    assert_eq!(again.tables, design.tables, "{text}");
    again.relations.sort_by_key(|relation| relation.from.table.clone());
    let mut relations = design.relations.clone();
    relations.sort_by_key(|relation| relation.from.table.clone());
    assert_eq!(again.relations, relations, "{text}");
    assert_eq!((again.enums, again.groups, again.note), (design.enums, design.groups, design.note));
}

#[test]
fn strange_names_survive() {
    let mut design = Design::default();
    let odd = r#"we"ird \ na.me"#;
    let columns = vec![
        Column { name: odd.into(), data_type: "timestamp(3) with time zone".into(), ..Column::default() },
        Column { name: "123".into(), data_type: "enum('a','b c')".into(), ..Column::default() },
    ];
    let index = Index::unique_column("123");
    let name = Name::new("a b", "note");
    design.tables.push(Table { name, columns, indexes: vec![index], ..Table::default() });
    let text = write(&design);
    assert_eq!(read(&text).map(|reading| reading.design), Ok(design), "{text}");
}

#[test]
fn an_error_names_its_line() {
    assert_eq!(message_of("Table a {\n  id int\n  x\n}"), "Line 3: x has no type");
    assert_eq!(message_of("\nTable a {\n  id int"), "Line 2: This block is not closed with }");
    assert_eq!(message_of("Table a {\n id int [note: 'x]\n}"), "Line 2: This text is not closed with '");
    assert_eq!(message_of("Table a {\n id int\n}\nRef: a.id > b.id"), "Line 4: There is no table called b");
    assert_eq!(message_of("Table a {\n id int [ref: > a.x]\n}"), "Line 2: a has no column called x");
    assert_eq!(message_of("Table a {\n id int\n id int\n}"), "Line 3: a has two columns called id");
    assert_eq!(
        message_of("Table a {\n id int\n}\nTable a {\n id int\n}"),
        "Line 4: There are two tables called a"
    );
    assert_eq!(message_of("Tabel a {}"), "Line 1: tabel does not start a block that Swale knows");
    assert_eq!(
        message_of("Table a {\n x double precision\n}"),
        "Line 2: A type with spaces needs quotes, such as \"double precision\""
    );
    assert_eq!(
        message_of("Table a {\n x int [default: hey]\n}"),
        "Line 2: Put hey in quotes, or in backticks if it is an expression"
    );
    assert_eq!(message_of("Table a {\n id int [pk\n}"), "Line 3: Expected , or ] after a setting, found }");
}

#[test]
fn no_cut_text_makes_it_panic() {
    for end in (0..SHOP.len()).step_by(3).filter(|end| SHOP.is_char_boundary(*end)) {
        _ = read(&SHOP[..end]);
        _ = read(&SHOP[end..]);
    }
}

#[test]
fn knows_where_a_column_can_be_added() {
    let source = "Table a {\n  id int // key\n  Note: 'x'\n}\nTable b { id int }\nTable c {\n}";
    let places = read(source).unwrap().places;
    assert!(source[..places[0].columns_end].ends_with("// key"));
    assert!(source[places[0].range.clone()].ends_with("'x'\n}"));
    assert!(source[..places[1].columns_end].ends_with("b { id int"));
    assert!(source[..places[2].columns_end].ends_with("c {"));
}

#[test]
fn an_expression_keeps_its_own_backticks() {
    let source = "Table a {\n  x text [default: ```x```]\n\n  checks {\n    `(``x`` <> '')`\n  }\n}\n";
    let design = read(source).unwrap().design;
    assert_eq!(design.tables[0].checks[0].expression, "(`x` <> '')");
    assert_eq!(read(&write(&design)).unwrap().design, design);
}
