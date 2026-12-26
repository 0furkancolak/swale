//! Turns values into the text on screen.

use crate::db::{MAX_CELL_CHARS, words::Words};

/// Adds the value as one line, with a sign when the rest was left on the server.
pub fn push_cell(text: &mut String, value: &str) {
    let mut characters = value.chars();
    text.extend(characters.by_ref().take(MAX_CELL_CHARS).map(space_for_control));
    if characters.next().is_some() {
        text.push('…');
    }
}

fn space_for_control(character: char) -> char {
    if character.is_control() { ' ' } else { character }
}

/// Puts each entry of valid JSON on a line of its own. Changes only the space between them, so numbers and the order
/// of the names stay as they are.
pub fn indent_json(json: &str) -> String {
    let mut text = String::with_capacity(json.len() * 2);
    let mut depth = 0;
    let mut is_in_string = false;
    let mut is_escaped = false;
    let mut last = ' ';
    for character in json.chars() {
        if is_in_string {
            text.push(character);
            is_in_string = is_escaped || character != '"';
            is_escaped = !is_escaped && character == '\\';
            last = character;
            continue;
        }
        if character.is_whitespace() {
            continue;
        }
        let is_opened = matches!(last, '{' | '[');
        let is_closing = matches!(character, '}' | ']');
        if is_closing {
            depth -= 1;
        }
        // An empty list or object stays on its line.
        if is_opened != is_closing || last == ',' {
            text.push('\n');
            text.extend(std::iter::repeat_n("  ", depth));
        }
        text.push(character);
        match character {
            '{' | '[' => depth += 1,
            ':' => text.push(' '),
            '"' => is_in_string = true,
            _ => {}
        }
        last = character;
    }
    text
}

/// `estimated_total` comes from server statistics and may be older than the rows on screen.
pub fn format_row_count(loaded: usize, has_more: bool, estimated_total: Option<u64>) -> String {
    format_count_of(Words::ROWS, loaded, has_more, estimated_total)
}

/// The same for what this engine calls its rows.
pub fn format_count_of(words: Words, loaded: usize, has_more: bool, estimated_total: Option<u64>) -> String {
    let loaded = loaded as u64;
    let loaded_rows = format!("{} {}", group_thousands(loaded), words.for_count(loaded));
    match estimated_total {
        _ if !has_more => loaded_rows,
        Some(total) if total > loaded => {
            format!("{loaded_rows} of about {}", group_thousands(total))
        }
        _ => format!("{loaded_rows}, more below"),
    }
}

pub fn format_changes(count: usize) -> String {
    format!("{} {}", group_thousands(count as u64), if count == 1 { "change" } else { "changes" })
}

pub fn format_changed_rows(count: u64) -> String {
    format!("{} {} changed", group_thousands(count), if count == 1 { "row" } else { "rows" })
}

pub fn group_thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        let digits_left = digits.len() - index;
        if index > 0 && digits_left.is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub fn format_bytes(bytes: u64) -> String {
    const KILOBYTE: u64 = 1024;
    const MEGABYTE: u64 = 1024 * KILOBYTE;
    const GIGABYTE: u64 = 1024 * MEGABYTE;
    match bytes {
        0..KILOBYTE => format!("{bytes} B"),
        KILOBYTE..MEGABYTE => format!("{} KB", bytes / KILOBYTE),
        MEGABYTE..GIGABYTE => format!("{:.1} MB", bytes as f64 / MEGABYTE as f64),
        _ => format!("{:.1} GB", bytes as f64 / GIGABYTE as f64),
    }
}

/// Such as "45 s", "12 min", "5 h" or "3 days", in the largest unit that fits.
pub fn format_seconds(seconds: u64) -> String {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    match seconds {
        0..MINUTE => format!("{seconds} s"),
        MINUTE..HOUR => format!("{} min", seconds / MINUTE),
        HOUR..DAY => format!("{} h", seconds / HOUR),
        _ if seconds < 2 * DAY => "1 day".to_owned(),
        _ => format!("{} days", group_thousands(seconds / DAY)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indents_json_without_changing_it() {
        let json = r#"{"b": 1.10, "a":[1,{"x\\\"":"[,]"}],"e":{},"f":[ ]}"#;
        let indented = indent_json(json);
        assert_eq!(
            indented,
            "{\n  \"b\": 1.10,\n  \"a\": [\n    1,\n    {\n      \"x\\\\\\\"\": \"[,]\"\n    }\n  ],\n  \"e\": {},\n  \"f\": []\n}"
        );
        assert_eq!(indent_json(&indented), indented);
        assert_eq!(indent_json("[\"[\",1]"), "[\n  \"[\",\n  1\n]");
    }

    #[test]
    fn a_cell_is_one_line_and_says_when_it_is_cut() {
        let format_cell = |value: &str| {
            let mut text = String::new();
            push_cell(&mut text, value);
            text
        };
        assert_eq!(format_cell("a\nb\tc"), "a b c");
        assert_eq!(format_cell(&"ğ".repeat(MAX_CELL_CHARS)), "ğ".repeat(MAX_CELL_CHARS));
        assert!(format_cell(&"ğ".repeat(MAX_CELL_CHARS + 1)).ends_with("ğ…"));
    }

    #[test]
    fn the_row_count_never_claims_an_estimate_it_disproved() {
        assert_eq!(format_row_count(1, false, None), "1 row");
        assert_eq!(format_row_count(200, true, Some(1_000_000)), "200 rows of about 1,000,000");
        assert_eq!(format_row_count(1_200, true, Some(150)), "1,200 rows, more below");
        assert_eq!(format_row_count(450, false, Some(9_000)), "450 rows");
        assert_eq!((format_changes(1), format_changes(1_200)), ("1 change".into(), "1,200 changes".into()));
        assert_eq!(format_changed_rows(1), "1 row changed");
        let keys = Words { one: "key", many: "keys" };
        assert_eq!(format_count_of(keys, 1, false, None), "1 key");
    }

    #[test]
    fn a_time_to_live_reads_in_its_largest_unit() {
        let texts = [59, 60, 7_199, 86_400, 172_800].map(format_seconds);
        assert_eq!(texts, ["59 s", "1 min", "1 h", "1 day", "2 days"]);
    }
}
