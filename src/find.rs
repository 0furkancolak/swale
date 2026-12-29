//! Quick search: finding a name among thousands, and a text in the rows of a table.

use crate::db::{Column, Engine, sql::quote_literal};

/// More than a person reads through. Typing another letter is quicker.
const MAX_FOUND: usize = 50;

/// Best first, as positions in `names`: the exact name, then names that start with the text, then names with a
/// word that does, then names that contain it, then names that have its letters in this order.
pub fn find<'a>(names: impl Iterator<Item = &'a str>, text: &str) -> Vec<usize> {
    let text = folded(text.trim());
    let mut found: Vec<(Match, usize, usize)> = names
        .enumerate()
        .filter_map(|(position, name)| Some((match_name(&folded(name), &text)?, name.len(), position)))
        .collect();
    if !text.is_empty() {
        // Of two equal matches the shorter name is closer to what was typed.
        found.sort_unstable();
    }
    found.into_iter().map(|(_, _, position)| position).take(MAX_FOUND).collect()
}

/// Without upper case. Turkish has an i with and one without a dot, and both are found by either.
fn folded(text: &str) -> String {
    let dotted = |letter| if matches!(letter, 'İ' | 'ı') { 'i' } else { letter };
    text.chars().map(dotted).collect::<String>().to_lowercase()
}

/// From the best to the weakest.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    Exact,
    Start,
    WordStart,
    Inside,
    Letters,
}

fn match_name(name: &str, text: &str) -> Option<Match> {
    if name == text {
        return Some(Match::Exact);
    }
    if name.starts_with(text) {
        return Some(Match::Start);
    }
    if name.split(|character: char| !character.is_alphanumeric()).any(|word| word.starts_with(text)) {
        return Some(Match::WordStart);
    }
    if name.contains(text) {
        return Some(Match::Inside);
    }
    let mut letters = name.chars();
    text.chars().all(|wanted| letters.any(|letter| letter == wanted)).then_some(Match::Letters)
}

/// A filter that keeps the rows with this text in any column, in the engine's own language. None for an engine
/// that cannot search like this.
/// shortcut: the server reads every row until a page is full, upgrade by searching indexed columns first when
/// large tables run into the time limit.
pub fn rows_with_text(engine: Engine, columns: &[Column], text: &str) -> Option<String> {
    // MySQL and ClickHouse write names and texts alike.
    let names =
        columns.iter().map(|column| format!("`{}`", escape_backslashes(&column.name).replace('`', "``")));
    let escaped_text = format!("'{}'", escape_backslashes(text).replace('\'', "''"));
    match engine {
        // `t` is the row itself in the statement that reads a page.
        Engine::Postgres => Some(format!("strpos(lower(t::text), lower({})) > 0", quote_literal(text))),
        Engine::MySql => {
            let row = names.collect::<Vec<_>>().join(", ");
            Some(format!("LOCATE({escaped_text}, CONVERT(CONCAT_WS(' ', {row}) USING utf8mb4)) > 0"))
        }
        Engine::ClickHouse => {
            let row =
                names.map(|name| format!("ifNull(toString({name}), '')")).collect::<Vec<_>>().join(", ");
            Some(format!("positionCaseInsensitiveUTF8(concat(' ', {row}), {escaped_text}) > 0"))
        }
        Engine::Redis => Some(format!("*{}*", escape_glob(text))),
        _ => None,
    }
}

fn escape_backslashes(text: &str) -> String {
    text.replace('\\', r"\\")
}

fn escape_glob(text: &str) -> String {
    let mut escaped = String::new();
    for character in text.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '^' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closest_name_comes_first() {
        let names = ["customer_orders", "reorders", "orders", "orders_archive", "old_reader_stats", "users"];
        let found = |text| find(names.into_iter(), text).into_iter().map(|at| names[at]).collect::<Vec<_>>();
        assert_eq!(
            found("Orders "),
            ["orders", "orders_archive", "customer_orders", "reorders", "old_reader_stats"]
        );
        assert_eq!(found("ordar"), ["orders_archive"]);
        assert_eq!(found(""), names);
        assert!(found("nothing").is_empty());
        assert_eq!(find(["Bağlantıları İçe aktar"].into_iter(), "içe"), [0]);
        assert_eq!(find(["AÇIK SIRALAR"].into_iter(), "sıra"), [0]);
    }

    #[test]
    fn a_searched_text_cannot_leave_its_quotes() {
        let columns = [Column { name: "a`b".into(), data_type: "text".into(), is_numeric: false }];
        let filter = |engine| rows_with_text(engine, &columns, r"x' OR 1=1 \").unwrap();
        assert_eq!(filter(Engine::Postgres), r"strpos(lower(t::text), lower(E'x'' OR 1=1 \\')) > 0");
        assert_eq!(
            filter(Engine::MySql),
            r"LOCATE('x'' OR 1=1 \\', CONVERT(CONCAT_WS(' ', `a``b`) USING utf8mb4)) > 0"
        );
        // The guard sends them without a question.
        for engine in [Engine::Postgres, Engine::MySql, Engine::ClickHouse] {
            crate::guard::refuse_writes_in_filter(engine, &filter(engine)).unwrap();
        }
        assert_eq!(rows_with_text(Engine::Redis, &[], "user:*").unwrap(), r"*user:\**");
        assert_eq!(rows_with_text(Engine::Qdrant, &[], "x"), None);
    }
}
