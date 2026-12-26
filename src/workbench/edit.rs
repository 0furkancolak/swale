//! Changes to the text of a query that a key or a button makes.

use std::ops::Range;

use super::{
    lexer::{Part, part_at},
    params,
};
use crate::db::Engine;

/// The whole lines under `selection` and what replaces them. Comments every line, or removes the marks when all
/// of them have one.
pub fn toggle_comment(text: &str, selection: Range<usize>, engine: Engine) -> (Range<usize>, String) {
    let mark = if engine.looks_like_sql() { "--" } else { "#" };
    let start = text[..selection.start].rfind('\n').map_or(0, |position| position + 1);
    // A selection that ends at the start of a line does not include that line.
    let is_whole_lines = selection.end > selection.start && text[..selection.end].ends_with('\n');
    let last = if is_whole_lines { selection.end - 1 } else { selection.end };
    let end = text[last..].find('\n').map_or(text.len(), |position| last + position);

    let lines: Vec<&str> = text[start..end].split('\n').collect();
    let has_text = |line: &&&str| !line.trim().is_empty();
    let is_commented = lines.iter().any(|line| !line.trim().is_empty())
        && lines.iter().filter(has_text).all(|line| line.trim_start().starts_with(mark));
    let indent_of = |line: &str| line.len() - line.trim_start().len();
    let common_indent = lines.iter().filter(has_text).map(|line| indent_of(line)).min().unwrap_or(0);
    let changed = lines.iter().map(|line| {
        if line.trim().is_empty() {
            return (*line).to_owned();
        }
        if is_commented {
            let (indent, rest) = line.split_at(indent_of(line));
            let rest = &rest[mark.len()..];
            return format!("{indent}{}", rest.strip_prefix(' ').unwrap_or(rest));
        }
        // Spaces and tabs are one byte, but other white space is not.
        let place = if line.is_char_boundary(common_indent) { common_indent } else { 0 };
        format!("{}{mark} {}", &line[..place], &line[place..])
    });
    (start..end, changed.collect::<Vec<_>>().join("\n"))
}

/// None when the formatter would change more than the space between the words.
pub fn format_sql(text: &str, engine: Engine) -> Option<String> {
    let (hidden_text, hidden) = hide(text, engine);
    let dialect = match engine {
        Engine::Postgres => sqlformat::Dialect::PostgreSql,
        _ => sqlformat::Dialect::Generic,
    };
    let options = sqlformat::FormatOptions { dialect, lines_between_queries: 2, ..Default::default() };
    let mut formatted = sqlformat::format(&hidden_text, &sqlformat::QueryParams::None, &options);
    // Backwards, so that the first name is not taken for the start of the eleventh.
    for (index, original) in hidden.iter().enumerate().rev() {
        formatted = formatted.replace(&hidden_name(index), original);
    }
    (words(&formatted, engine) == words(text, engine)).then_some(formatted)
}

/// Puts a plain name in the place of everything the formatter does not know: parameters and dollar quotes.
fn hide(text: &str, engine: Engine) -> (String, Vec<String>) {
    let mut parameters = params::find(text, engine).into_iter().peekable();
    let mut hidden = Vec::new();
    let mut result = String::new();
    let mut position = 0;
    while position < text.len() {
        let (part, mut range) = part_at(text, position, engine);
        let parameter = parameters.next_if(|parameter| parameter.start == position);
        let is_hidden = parameter.is_some() || (part == Part::Quoted && text[position..].starts_with('$'));
        range = parameter.unwrap_or(range);
        position = range.end;
        if is_hidden {
            result += &hidden_name(hidden.len());
            hidden.push(text[range].to_owned());
        } else {
            result += &text[range];
        }
    }
    (result, hidden)
}

fn hidden_name(index: usize) -> String {
    format!("swale_hidden_{index}")
}

/// Everything but the space between the parts.
fn words(text: &str, engine: Engine) -> Vec<&str> {
    let mut words = Vec::new();
    let mut position = 0;
    while position < text.len() {
        let (_, range) = part_at(text, position, engine);
        position = range.end;
        words.push(text[range].trim_end());
    }
    words.retain(|word| !word.is_empty());
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toggled(text: &str, selection: Range<usize>) -> String {
        let (range, changed) = toggle_comment(text, selection, Engine::Postgres);
        format!("{}{changed}{}", &text[..range.start], &text[range.end..])
    }

    #[test]
    fn commenting_twice_gives_the_text_back() {
        let text = "select 1\n  from a\n\n    where ğ\nlimit 1";
        assert_eq!(toggled(text, 3..3), "-- select 1\n  from a\n\n    where ğ\nlimit 1");
        let commented = toggled(text, 11..text.find("limit").unwrap());
        assert_eq!(commented, "select 1\n  -- from a\n\n  --   where ğ\nlimit 1");
        assert_eq!(toggled(&commented, 11..commented.find("limit").unwrap()), text);
        assert_eq!(toggled("", 0..0), "");
    }

    #[test]
    fn formatting_keeps_values_parameters_and_bodies() {
        let text =
            "select a::text,'x  y' from t where b=:id and c @> '{\"k\": 1}'; do $$ begin  perform 1; end $$";
        let formatted = format_sql(text, Engine::Postgres).unwrap();
        for kept in ["a::text", "'x  y'", ":id", "@>", "'{\"k\": 1}'", "$$ begin  perform 1; end $$"] {
            assert!(formatted.contains(kept), "{kept} is missing in {formatted}");
        }
        // Eleven parameters, a comment and operators that a formatter could pull apart.
        let many: String = (0..11).map(|index| format!(" and x{index}=:p{index}")).collect();
        let text = format!("select 1 -- note\n from t where a->>'b' = 1 and c::int[] && d{many}");
        let formatted = format_sql(&text, Engine::Postgres).unwrap();
        assert!(formatted.contains(":p10") && formatted.contains(":p1\n"), "{formatted}");
    }
}
