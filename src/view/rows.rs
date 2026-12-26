//! Rows in one block of text. A separate string per cell would cost several times the memory of the values.

use crate::db::{MAX_CELL_CHARS, Row};

/// Values are kept whole until this much is held, and then only their start.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
pub struct Rows {
    column_count: usize,
    text: String,
    cells: Vec<Cell>,
    /// Some values did not fit whole.
    pub is_shortened: bool,
}

/// A cell starts where the one before it ends.
struct Cell {
    end: u32,
    is_null: bool,
}

impl Rows {
    pub fn new(column_count: usize) -> Self {
        Self { column_count, ..Self::default() }
    }

    pub fn len(&self) -> usize {
        self.cells.len().checked_div(self.column_count).unwrap_or(0)
    }

    pub fn bytes(&self) -> usize {
        self.text.len() + self.cells.len() * size_of::<Cell>()
    }

    pub fn push(&mut self, row: &Row) {
        for column in 0..self.column_count {
            let value = row.get(column).and_then(Option::as_deref);
            let has_room = self.bytes() < MAX_BYTES;
            if let Some(value) = value {
                // One character more than a page holds, so the cell still looks cut.
                let kept = if has_room { value } else { start_of(value, MAX_CELL_CHARS + 1) };
                self.is_shortened |= kept.len() < value.len();
                self.text.push_str(kept);
            }
            // Four gigabytes are out of reach, because long values are cut before that.
            self.cells.push(Cell { end: self.text.len() as u32, is_null: value.is_none() });
        }
    }

    /// None is NULL.
    pub fn get(&self, row: usize, column: usize) -> Option<&str> {
        let index = row * self.column_count + column;
        let cell = &self.cells[index];
        let start = if index == 0 { 0 } else { self.cells[index - 1].end };
        (!cell.is_null).then(|| &self.text[start as usize..cell.end as usize])
    }

    pub fn row(&self, row: usize) -> Row {
        (0..self.column_count).map(|column| self.get(row, column).map(str::to_owned)).collect()
    }

    pub fn shrink(&mut self) {
        self.text.shrink_to_fit();
        self.cells.shrink_to_fit();
    }
}

/// The first characters of a text, all of it when it is shorter.
pub fn start_of(text: &str, max_chars: usize) -> &str {
    text.char_indices().nth(max_chars).map_or(text, |(end, _)| &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_back_every_cell_and_tells_null_from_empty() {
        let mut rows = Rows::new(3);
        let first = vec![None, Some("ğü".into()), Some(String::new())];
        let second = vec![Some("a\nb".into()), None, Some("son".into())];
        rows.push(&first);
        rows.push(&second);
        assert_eq!((rows.len(), rows.row(0), rows.row(1)), (2, first, second));
        assert_eq!(rows.get(1, 0), Some("a\nb"));
        assert_eq!(Rows::default().len(), 0);
    }

    #[test]
    fn keeps_long_values_whole_until_there_is_no_room() {
        let mut rows = Rows::new(1);
        let long = "ğ".repeat(600);
        rows.push(&vec![Some(long.clone())]);
        assert_eq!((rows.get(0, 0), rows.is_shortened), (Some(long.as_str()), false));
        rows.push(&vec![Some("x".repeat(MAX_BYTES))]);
        rows.push(&vec![Some(long)]);
        assert_eq!(rows.get(2, 0).unwrap().chars().count(), MAX_CELL_CHARS + 1);
        assert!(rows.is_shortened);
    }
}
