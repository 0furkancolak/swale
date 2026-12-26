//! What a database looks like, without its rows.

use std::fmt;

/// Tables and what connects them. The same whether it was read from a server or written by a person.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Design {
    pub name: Option<String>,
    /// As the person wrote it, such as "PostgreSQL".
    pub database_type: Option<String>,
    pub note: Option<String>,
    pub tables: Vec<Table>,
    pub relations: Vec<Relation>,
    pub enums: Vec<Enum>,
    pub groups: Vec<Group>,
}

/// The name of a table or an enum.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name {
    /// Empty for the usual one: `public` on PostgreSQL, the current database on MySQL.
    pub schema: String,
    pub name: String,
}

impl Name {
    pub fn new(schema: &str, name: &str) -> Self {
        let schema = if schema == "public" { "" } else { schema };
        Self { schema: schema.to_owned(), name: name.to_owned() }
    }

    pub fn plain(name: &str) -> Self {
        Self::new("", name)
    }
}

impl fmt::Display for Name {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.schema.is_empty() {
            formatter.write_str(&self.name)
        } else {
            write!(formatter, "{}.{}", self.schema, self.name)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub name: Name,
    pub alias: Option<String>,
    /// Such as "#3498DB".
    pub color: Option<String>,
    pub note: Option<String>,
    pub columns: Vec<Column>,
    /// Column names in key order.
    pub primary_key: Vec<String>,
    /// Known only when read from a server, and not part of a design.
    pub primary_key_name: Option<String>,
    /// Holds unique columns too, as an index of one column.
    pub indexes: Vec<Index>,
    pub checks: Vec<Check>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// As written, or the name of an enum.
    pub data_type: String,
    pub is_required: bool,
    /// The server counts up when no value is given.
    pub increments: bool,
    pub default: Option<DefaultValue>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultValue {
    Text(String),
    /// A number, true, false or null.
    Literal(String),
    Expression(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub name: Option<String>,
    pub parts: Vec<IndexPart>,
    pub is_unique: bool,
    /// Such as "btree" or "gin". None for the usual one.
    pub method: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexPart {
    pub value: IndexValue,
    pub is_descending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexValue {
    Column(String),
    Expression(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: Option<String>,
    pub expression: String,
}

/// One line between two tables.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relation {
    pub name: Option<String>,
    /// The end whose columns hold the foreign key.
    pub from: End,
    pub to: End,
    pub kind: RelationKind,
    pub on_delete: Option<Action>,
    pub on_update: Option<Action>,
    pub color: Option<String>,
    pub note: Option<String>,
    /// Drawn, but not wanted in the database.
    pub is_inactive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    pub table: Name,
    pub columns: Vec<String>,
    /// Marked with `?` in DBML.
    pub is_optional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationKind {
    ManyToOne,
    OneToOne,
    /// Needs a table between the two in a real database.
    ManyToMany,
}

/// What happens to the row with the foreign key when the other one goes or changes its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl Action {
    pub const ALL: [Self; 5] =
        [Self::NoAction, Self::Restrict, Self::Cascade, Self::SetNull, Self::SetDefault];

    /// The same words in DBML and SQL.
    pub fn words(self) -> &'static str {
        match self {
            Self::NoAction => "no action",
            Self::Restrict => "restrict",
            Self::Cascade => "cascade",
            Self::SetNull => "set null",
            Self::SetDefault => "set default",
        }
    }

    pub fn of_words(words: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.words().eq_ignore_ascii_case(words))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Enum {
    pub name: Name,
    pub values: Vec<EnumValue>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumValue {
    pub name: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub tables: Vec<Name>,
    pub color: Option<String>,
    pub note: Option<String>,
}

impl Design {
    pub fn table(&self, name: &Name) -> Option<&Table> {
        self.tables.iter().find(|table| table.name == *name)
    }

    /// The enum a column's type names, if it names one.
    pub fn enum_of_type(&self, data_type: &str) -> Option<&Enum> {
        self.enums.iter().find(|item| item.name.to_string() == data_type)
    }
}

impl Table {
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.name == name)
    }

    /// Whether the server lets no two rows have the same value here.
    pub fn is_unique(&self, column: &str) -> bool {
        self.primary_key == [column]
            || self.indexes.iter().any(|index| index.is_unique && index.only_column() == Some(column))
    }
}

impl Index {
    pub fn unique_column(name: &str) -> Self {
        let parts = vec![IndexPart { value: IndexValue::Column(name.to_owned()), is_descending: false }];
        Self { parts, is_unique: true, ..Self::default() }
    }

    pub fn only_column(&self) -> Option<&str> {
        match self.parts.as_slice() {
            [IndexPart { value: IndexValue::Column(name), .. }] => Some(name),
            _ => None,
        }
    }
}
