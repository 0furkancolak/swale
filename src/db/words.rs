//! What each engine calls the things it holds, so that nobody reads "rows" above a list of keys.

use super::Engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    pub one: &'static str,
    pub many: &'static str,
}

impl Words {
    pub const ROWS: Self = Self { one: phrase!("row"), many: phrase!("rows") };

    /// In the language of the window. The fields are English.
    pub fn for_count(self, count: u64) -> String {
        tr!(if count == 1 { self.one } else { self.many })
    }

    /// With "a" or "an" before it.
    pub fn with_article(self) -> String {
        let article = if self.one.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
        format!("{article} {}", self.one)
    }
}

impl Engine {
    pub fn rows_are_called(self) -> Words {
        match self {
            Self::Redis => Words { one: phrase!("key"), many: phrase!("keys") },
            Self::MongoDb | Self::Elasticsearch => {
                Words { one: phrase!("document"), many: phrase!("documents") }
            }
            Self::Qdrant => Words { one: phrase!("point"), many: phrase!("points") },
            _ => Words::ROWS,
        }
    }

    pub fn tables_are_called(self) -> Words {
        match self {
            Self::MongoDb | Self::Qdrant => {
                Words { one: phrase!("collection"), many: phrase!("collections") }
            }
            Self::Elasticsearch => Words { one: phrase!("index"), many: phrase!("indexes") },
            _ => Words { one: phrase!("table"), many: phrase!("tables") },
        }
    }

    pub fn columns_are_called(self) -> Words {
        match self {
            Self::MongoDb | Self::Qdrant | Self::Elasticsearch => {
                Words { one: phrase!("field"), many: phrase!("fields") }
            }
            _ => Words { one: phrase!("column"), many: phrase!("columns") },
        }
    }
}
