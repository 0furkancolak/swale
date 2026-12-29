//! DBML, the language of dbdiagram.io: https://dbml.dbdiagram.io/docs
//!
//! Tables, partials, enums, relations, groups, checks, indexes and notes are read. Sticky notes, sample records,
//! views, metadata, dependencies, imports and custom settings stay in the text and are listed as notices.

mod read;
mod tokens;
mod write;

use std::{fmt, ops::Range};

use super::model::Design;

pub use read::read;
pub use write::{name as write_name, relation as write_relation, write};

/// Why a text is not a design.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// Counted from 1.
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&tr!("Line %{line}: %{message}", line = self.line, message = self.message))
    }
}

impl std::error::Error for Problem {}

#[derive(Debug, Default)]
pub struct Reading {
    pub design: Design,
    /// Where each table of the design is written, in the same order.
    pub places: Vec<Place>,
    /// What was understood but has no effect here.
    pub notices: Vec<Problem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The bytes from the word Table to the closing brace.
    pub range: Range<usize>,
    /// Where another column can be added.
    pub columns_end: usize,
}

#[cfg(test)]
mod tests;
