use super::*;
use crate::{
    db::Engine,
    diagram::dbml::read,
    guard::{Class, classify},
};

fn design(text: &str) -> Design {
    read(text).unwrap().design
}

fn difference(live: &str, wanted: &str, dialect: Dialect, answers: &[Answer]) -> Difference {
    compare(&design(live), &design(wanted), dialect, answers).unwrap()
}

fn chosen_at_first(difference: &Difference) -> Vec<String> {
    let is_chosen: Vec<_> = difference.steps.iter().map(Step::is_chosen_at_first).collect();
    difference.sql(&is_chosen).unwrap()
}

fn all(difference: &Difference) -> Vec<String> {
    difference.sql(&vec![true; difference.steps.len()]).unwrap()
}

const LIVE: &str = "
Table users {
  id bigint [pk, increment]
  email varchar(200) [not null]
  phone text
  city text
  indexes { email [unique, name: 'users_email'] }
}
Table old { id int [pk] }
Table orders { id int [pk]\n }
Ref orders_old: orders.id > old.id";

#[test]
fn the_same_design_has_no_steps() {
    for dialect in Dialect::ALL {
        let same = difference(LIVE, LIVE, dialect, &[]);
        assert!(same.is_empty(), "{same:?}");
    }
}

#[test]
fn an_integer_key_of_sqlite_counts_up_without_being_told() {
    let (live, wanted) = ("Table a { id integer [pk, increment] }", "Table a { id integer [pk] }");
    assert!(difference(live, wanted, Dialect::Sqlite, &[]).is_empty());
    assert!(!difference(live, wanted, Dialect::Postgres, &[]).is_empty());
}

#[test]
fn what_loses_data_is_left_out_until_chosen() {
    let wanted = "
Table users {
  id bigint [pk, increment]
  email varchar(100) [not null]
  phone text [not null]
  created_at timestamp [default: `now()`]
}
Table orders { id bigint [pk]\n }";
    let found = difference(LIVE, wanted, Dialect::Postgres, &[]);
    assert_eq!(found.questions, []);
    let safe = [
        "ALTER TABLE \"users\" ADD COLUMN \"created_at\" timestamp without time zone DEFAULT now()",
        "ALTER TABLE \"orders\" ALTER COLUMN \"id\" TYPE bigint USING \"id\"::bigint",
    ];
    assert_eq!(chosen_at_first(&found), safe);
    let risky: Vec<_> =
        found.steps.iter().filter(|step| !step.is_chosen_at_first()).map(|step| &step.title).collect();
    assert_eq!(
        risky,
        [
            "Drop the unique index on users (email)",
            "Change users.email from character varying(200) to character varying(100)",
            "Require a value in users.phone",
            "Drop column users.city",
            "Drop table old",
        ]
    );
    // The relation goes before the table it points to.
    let everything = all(&found);
    let end = &everything[everything.len() - 2..];
    assert_eq!(end, ["ALTER TABLE \"orders\" DROP CONSTRAINT \"orders_old\"", "DROP TABLE \"old\""]);
}

#[test]
fn a_possible_rename_is_a_question() {
    let live = "Table users {\n id int [pk]\n mail text\n}";
    let wanted = "Table people {\n id int [pk]\n email text\n}";
    let asked = difference(live, wanted, Dialect::Postgres, &[]);
    let table = Rename::Table { from: Name::plain("users"), to: Name::plain("people") };
    assert_eq!(asked.questions, std::slice::from_ref(&table));

    let mut answers = vec![Answer { rename: table.clone(), is_same: true }];
    let asked = difference(live, wanted, Dialect::Postgres, &answers);
    let column = Rename::Column { table: Name::plain("people"), from: "mail".into(), to: "email".into() };
    assert_eq!(asked.questions, std::slice::from_ref(&column));

    answers.push(Answer { rename: column, is_same: true });
    let renamed = difference(live, wanted, Dialect::Postgres, &answers);
    assert_eq!(renamed.questions, []);
    assert_eq!(
        chosen_at_first(&renamed),
        [
            "ALTER TABLE \"users\" RENAME TO \"people\"",
            "ALTER TABLE \"people\" RENAME COLUMN \"mail\" TO \"email\""
        ]
    );

    let apart = [Answer { rename: table, is_same: false }];
    let apart = difference(live, wanted, Dialect::Postgres, &apart);
    assert_eq!(apart.questions, []);
    assert_eq!(chosen_at_first(&apart).len(), 1);
    assert!(all(&apart).iter().any(|statement| statement == "DROP TABLE \"users\""));
}

#[test]
fn empty_values_are_looked_for_under_the_old_name() {
    let live = "Table a {\n id int [pk]\n mail text\n}";
    let wanted = "Table a {\n id int [pk]\n email text [not null]\n}";
    let rename = Rename::Column { table: Name::plain("a"), from: "mail".into(), to: "email".into() };
    let answers = [Answer { rename, is_same: true }];
    let mut found = difference(live, wanted, Dialect::Postgres, &answers);
    let queries = found.empty_value_queries();
    assert_eq!(queries, [(1, "SELECT 1 FROM \"a\" WHERE \"mail\" IS NULL LIMIT 1".to_owned())]);
    assert!(!found.steps[1].is_chosen_at_first());
    found.found_empty_values(1, false);
    assert!(found.steps[1].is_chosen_at_first());
}

#[test]
fn mysql_gets_whole_columns_with_only_what_was_chosen() {
    let live = "Table a {\n id int [pk]\n name varchar(200) [note: 'Full']\n}";
    let wanted = "Table a {\n id int [pk]\n name varchar(100) [not null, default: 'x', note: 'Full']\n}";
    let found = difference(live, wanted, Dialect::MySql, &[]);
    let statements = chosen_at_first(&found);
    assert_eq!(statements, ["ALTER TABLE `a` MODIFY COLUMN `name` varchar(200) DEFAULT 'x' COMMENT 'Full'"]);
    let last = all(&found).pop().unwrap();
    assert_eq!(last, "ALTER TABLE `a` MODIFY COLUMN `name` varchar(100) NOT NULL DEFAULT 'x' COMMENT 'Full'");
}

#[test]
fn sqlite_says_what_it_cannot_do() {
    let live = "Table a {\n id int [pk]\n name text\n}";
    let wanted = "Table a {\n id int [pk]\n name int\n city text\n}\nTable b {\n a_id int [ref: > a.id]\n}";
    let found = difference(live, wanted, Dialect::Sqlite, &[]);
    let impossible: Vec<_> =
        found.steps.iter().filter(|step| !step.is_possible()).map(|step| step.title.as_str()).collect();
    assert_eq!(impossible, ["Change a.name from text to int"]);
    let statements = all(&found);
    assert_eq!(statements.len(), 2);
    assert!(statements[0].contains("FOREIGN KEY (\"a_id\") REFERENCES \"a\" (\"id\")"));
}

#[test]
fn a_many_to_many_relation_becomes_a_table() {
    let text = "Table a {\n id serial [pk]\n}\nTable b {\n id uuid [pk]\n}\nRef: a.id <> b.id";
    let statements = create_all(&design(text), Dialect::Postgres).unwrap();
    assert!(
        statements[2].starts_with("CREATE TABLE \"a_b\" (\n  \"a_id\" integer NOT NULL,\n  \"b_id\" uuid")
    );
    assert_eq!(statements.len(), 5);
}

#[test]
fn hostile_text_in_a_design_is_refused() {
    for column in [
        "id int [default: `0); DROP TABLE users; --`]",
        "id \"int, DROP COLUMN name\"",
        "id int [check: `true) ; DROP TABLE users`]",
    ] {
        let text = format!("Table a {{\n {column}\n}}");
        assert!(create_all(&design(&text), Dialect::Postgres).is_err(), "{column}");
    }
    let quoted =
        create_all(&design("Table \"a\\\"; DROP TABLE users; --\" {\n id int\n}"), Dialect::Postgres);
    assert_eq!(quoted.unwrap(), ["CREATE TABLE \"a\"\"; DROP TABLE users; --\" (\n  \"id\" integer\n)"]);
}

#[test]
fn the_review_knows_what_a_text_of_steps_does() {
    let class = |statements: &[&str], dialect, engine| {
        let statements: Vec<_> = statements.iter().map(ToString::to_string).collect();
        classify(engine, &as_one_text(&statements, dialect))
    };
    let builds = ["CREATE TABLE a (id bigint PRIMARY KEY)", "CREATE INDEX a_id ON a (id)"];
    let drops = ["CREATE TABLE a (id bigint PRIMARY KEY)", "DROP TABLE b"];
    for (dialect, engine) in [
        (Dialect::Postgres, Engine::Postgres),
        (Dialect::MySql, Engine::MySql),
        (Dialect::Sqlite, Engine::Sqlite),
    ] {
        // The transaction that SQLite needs around several statements asks for the typed name.
        let several = if dialect == Dialect::Sqlite { Class::Destroys } else { Class::Changes };
        assert_eq!(class(&builds, dialect, engine), several, "{dialect:?}");
        assert_eq!(class(&builds[..1], dialect, engine), Class::Changes, "{dialect:?}");
        assert_eq!(class(&drops, dialect, engine), Class::Destroys, "{dialect:?}");
    }
}
