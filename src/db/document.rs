//! One document with the type of each value, for engines whose rows are really documents or points.

use serde_json::Value;

pub enum Node {
    Value {
        /// As the server calls it, such as "objectId".
        kind: &'static str,
        text: String,
    },
    Fields(Vec<(String, Node)>),
    List(Vec<Node>),
}

impl Node {
    pub fn value(kind: &'static str, text: impl Into<String>) -> Self {
        Self::Value { kind, text: text.into() }
    }

    pub fn of_json(value: Value) -> Self {
        match value {
            Value::Null => Self::value("null", "null"),
            Value::Bool(value) => Self::value("bool", value.to_string()),
            Value::Number(number) => Self::value("number", number.to_string()),
            Value::String(text) => Self::value("string", text),
            Value::Array(items) => Self::List(items.into_iter().map(Self::of_json).collect()),
            Value::Object(fields) => {
                Self::Fields(fields.into_iter().map(|(name, value)| (name, Self::of_json(value))).collect())
            }
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Value { .. } => 0,
            Self::Fields(fields) => fields.len(),
            Self::List(items) => items.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
