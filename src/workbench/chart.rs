//! Chooses what to draw from the answer to a query.

/// More points than this are neither readable nor fast.
pub const MAX_POINTS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Line,
    Bar,
}

/// Which columns make the chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub kind: Kind,
    /// None numbers the rows.
    pub label: Option<usize>,
    pub value: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub label: String,
    pub value: f64,
}

/// The columns with a number in every row that is not NULL.
pub fn number_columns<'a>(
    columns: usize,
    rows: usize,
    value: impl Fn(usize, usize) -> Option<&'a str>,
) -> Vec<usize> {
    let is_number = |column: &usize| {
        let mut values = (0..rows.min(MAX_POINTS)).filter_map(|row| value(row, *column)).peekable();
        values.peek().is_some() && values.all(|value| read_number(value).is_some())
    };
    (0..columns).filter(is_number).collect()
}

/// A first guess: names on the bottom as bars, dates or numbers as a line. None without numbers.
pub fn suggest<'a>(
    columns: usize,
    rows: usize,
    value: impl Fn(usize, usize) -> Option<&'a str>,
) -> Option<Choice> {
    let numbers = number_columns(columns, rows, &value);
    let text_column = (0..columns).find(|column| !numbers.contains(column));
    let label = text_column.or(numbers.first().copied().filter(|_| numbers.len() > 1));
    let measured = numbers.iter().copied().find(|column| Some(*column) != label)?;
    let is_ordered = label.is_none_or(|label| {
        numbers.contains(&label)
            || (0..rows).filter_map(|row| value(row, label)).take(5).all(looks_like_a_date)
    });
    Some(Choice { kind: if is_ordered { Kind::Line } else { Kind::Bar }, label, value: measured })
}

/// Rows without a number are left out.
pub fn points<'a>(
    choice: &Choice,
    rows: usize,
    value: impl Fn(usize, usize) -> Option<&'a str>,
) -> Vec<Point> {
    let point = |row: usize| {
        let label = match choice.label {
            Some(column) => value(row, column).unwrap_or("NULL").to_owned(),
            None => (row + 1).to_string(),
        };
        Some(Point { label, value: read_number(value(row, choice.value)?)? })
    };
    (0..rows.min(MAX_POINTS)).filter_map(point).collect()
}

/// `nan` and `infinity` are numbers to Rust and cannot be drawn.
fn read_number(text: &str) -> Option<f64> {
    text.trim().parse().ok().filter(|number: &f64| number.is_finite())
}

fn looks_like_a_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 7 && bytes[..4].iter().all(u8::is_ascii_digit) && bytes[4] == b'-'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guess(rows: &[&[Option<&str>]]) -> (Option<Choice>, Vec<Point>) {
        let value = |row: usize, column: usize| rows[row][column];
        let choice = suggest(rows[0].len(), rows.len(), value);
        let points = choice.as_ref().map(|choice| points(choice, rows.len(), value)).unwrap_or_default();
        (choice, points)
    }

    #[test]
    fn guesses_the_labels_and_the_numbers() {
        let (choice, points) =
            guess(&[&[Some("Berlin"), Some("3.5")], &[None, Some("4")], &[Some("Bursa"), None]]);
        assert_eq!(choice, Some(Choice { kind: Kind::Bar, label: Some(0), value: 1 }));
        assert_eq!(points.len(), 2);
        assert_eq!(points[1], Point { label: "NULL".into(), value: 4. });

        let (by_day, _) = guess(&[&[Some("10"), Some("2026-12-01")], &[Some("12"), Some("2026-12-02")]]);
        assert_eq!(by_day, Some(Choice { kind: Kind::Line, label: Some(1), value: 0 }));
        let (only_numbers, points) = guess(&[&[Some("5")], &[Some("-6")]]);
        assert_eq!(only_numbers, Some(Choice { kind: Kind::Line, label: None, value: 0 }));
        assert_eq!(points[1].label, "2");
        assert_eq!(guess(&[&[Some("NaN"), Some("a")]]).0, None);
    }
}
