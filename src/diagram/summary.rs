//! What a changed design adds, changes and removes, in words. The diagram shows tables, columns and lines; this
//! also names what it cannot show, such as an index or a note.

use super::{
    dbml::Problem,
    model::{Design, IndexValue, Relation, Table},
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

impl Summary {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }

    /// Compares two lists of things that have a name.
    fn compare<T: PartialEq>(&mut self, old: &[T], new: &[T], describe: impl Fn(&T) -> String) {
        for before in old {
            let name = describe(before);
            match new.iter().find(|after| describe(after) == name) {
                None => self.removed.push(name),
                Some(after) if after != before => self.changed.push(name),
                Some(_) => {}
            }
        }
        let is_new = |after: &&T| !old.iter().any(|before| describe(before) == describe(after));
        self.added.extend(new.iter().filter(is_new).map(&describe));
    }

    fn compare_table(&mut self, old: &Table, new: &Table) {
        let name = &new.name;
        self.compare(&old.columns, &new.columns, |column| {
            tr!("Column %{name}.%{column}", name, column = column.name)
        });
        self.compare(&old.indexes, &new.indexes, |index| {
            let parts = index.parts.iter().map(|part| match &part.value {
                IndexValue::Column(text) | IndexValue::Expression(text) => text.as_str(),
            });
            let kind = if index.is_unique { tr!("Unique index") } else { tr!("Index") };
            tr!("%{kind} on %{name} (%{parts})", kind, name, parts = parts.collect::<Vec<_>>().join(", "))
        });
        self.compare(&old.checks, &new.checks, |check| {
            tr!("Check on %{name}: %{expression}", name, expression = check.expression)
        });
        self.compare_text(&tr!("Note of %{name}", name), old.note.as_deref(), new.note.as_deref());
        if old.primary_key != new.primary_key {
            self.changed.push(tr!("Primary key of %{name}", name));
        }
        if (&old.color, &old.alias) != (&new.color, &new.alias) {
            self.changed.push(tr!("Look of %{name}", name));
        }
    }

    fn compare_text(&mut self, what: &str, old: Option<&str>, new: Option<&str>) {
        let list = match (old, new) {
            (None, Some(_)) => &mut self.added,
            (Some(_), None) => &mut self.removed,
            (old, new) if old != new => &mut self.changed,
            _ => return,
        };
        list.push(what.to_owned());
    }
}

pub fn summarize(old: &Design, new: &Design) -> Summary {
    let mut summary = Summary::default();
    let names = |tables: &[Table]| tables.iter().map(|table| table.name.clone()).collect::<Vec<_>>();
    summary.compare(&names(&old.tables), &names(&new.tables), |name| tr!("Table %{name}", name));
    for table in &new.tables {
        if let Some(before) = old.table(&table.name) {
            summary.compare_table(before, table);
        }
    }
    summary.compare(&old.relations, &new.relations, describe_relation);
    summary.compare(&old.enums, &new.enums, |item| tr!("Enum %{item}", item = item.name));
    for item in &new.enums {
        if let Some(before) = old.enums.iter().find(|before| before.name == item.name) {
            summary.compare(&before.values, &item.values, |value| {
                tr!("Value %{item}.%{value}", item = item.name, value = value.name)
            });
        }
    }
    summary.compare(&old.groups, &new.groups, |group| tr!("Group %{group}", group = group.name));
    summary.compare_text(&tr!("Name of the project"), old.name.as_deref(), new.name.as_deref());
    summary.compare_text(
        &tr!("Database of the project"),
        old.database_type.as_deref(),
        new.database_type.as_deref(),
    );
    summary.compare_text(&tr!("Note of the project"), old.note.as_deref(), new.note.as_deref());
    summary
}

/// What a new text loses although it is no part of the design: comments, and blocks that Swale only keeps.
pub fn lost_text(old: (&str, &[Problem]), new: (&str, &[Problem])) -> Vec<String> {
    let comments = |text: &str| {
        let lines = text.lines().map(str::trim).filter(|line| line.starts_with("//"));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    let kept = comments(new.0);
    let lost_comments = comments(old.0).into_iter().filter(|comment| !kept.contains(comment));
    let mut lost: Vec<_> = lost_comments.map(|comment| tr!("Comment %{comment}", comment)).collect();
    let is_kept = |notice: &&Problem| new.1.iter().any(|other| other.message == notice.message);
    lost.extend(old.1.iter().filter(|notice| !is_kept(notice)).map(|notice| notice.message.clone()));
    lost
}

fn describe_relation(relation: &Relation) -> String {
    let end = |end: &super::model::End| format!("{}.{}", end.table, end.columns.join(", "));
    tr!("Relation %{from} to %{to}", from = end(&relation.from), to = end(&relation.to))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::dbml::read;

    #[test]
    fn names_what_goes_even_if_no_card_shows_it() {
        let old = "// keep me
            Enum state {\n open\n closed\n}
            Table a {\n id int [pk]\n name text [note: 'x']\n state state\n indexes {\n  (name)\n }\n}
            Table b {\n id int [pk]\n a int [ref: > a.id]\n}";
        let new = "Enum state {\n open\n}
            Table a {\n id int [pk]\n name text\n state state\n}
            Table c {\n id int [pk]\n}";
        let (old_reading, new_reading) = (read(old).unwrap(), read(new).unwrap());
        let summary = summarize(&old_reading.design, &new_reading.design);
        assert_eq!(summary.added, ["Table c"]);
        assert_eq!(summary.changed, ["Column a.name", "Enum state"]);
        let gone = ["Table b", "Index on a (name)", "Relation b.a to a.id", "Value state.closed"];
        assert_eq!(summary.removed, gone);
        assert!(summarize(&old_reading.design, &old_reading.design).is_empty());
        let lost = lost_text((old, &old_reading.notices), (new, &new_reading.notices));
        assert_eq!(lost, ["Comment // keep me"]);
    }
}
