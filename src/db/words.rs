//! What each engine calls the things it holds, so that nobody reads "rows" above a list of keys.

use super::Engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Words {
    pub one: &'static str,
    pub many: &'static str,
}

impl Words {
    pub const ROWS: Self = Self { one: "row", many: "rows" };

    pub fn for_count(self, count: u64) -> &'static str {
        if count == 1 { self.one } else { self.many }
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
            Self::Redis => Words { one: "key", many: "keys" },
            Self::MongoDb | Self::Elasticsearch => Words { one: "document", many: "documents" },
            Self::Qdrant => Words { one: "point", many: "points" },
            _ => Words::ROWS,
        }
    }

    pub fn tables_are_called(self) -> Words {
        match self {
            Self::MongoDb | Self::Qdrant => Words { one: "collection", many: "collections" },
            Self::Elasticsearch => Words { one: "index", many: "indexes" },
            _ => Words { one: "table", many: "tables" },
        }
    }

    pub fn columns_are_called(self) -> Words {
        match self {
            Self::MongoDb | Self::Qdrant | Self::Elasticsearch => Words { one: "field", many: "fields" },
            _ => Words { one: "column", many: "columns" },
        }
    }
}
