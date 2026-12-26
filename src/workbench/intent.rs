//! Tells a query from a question, for the one field that takes both.

use super::lexer::{Part, is_word_character, part_at};
use crate::db::Engine;

/// What statements begin with. Some of them begin a sentence just as well.
const FIRST_WORDS: &[&str] = &[
    "alter", "analyze", "begin", "call", "commit", "create", "delete", "desc", "describe", "drop", "exec",
    "execute", "explain", "grant", "insert", "kill", "merge", "optimize", "pragma", "refresh", "reindex",
    "rename", "replace", "revoke", "rollback", "select", "set", "show", "table", "truncate", "update", "use",
    "vacuum", "values", "with",
];
/// They make a sentence of it, as in "show me the latest orders".
const SENTENCE_WORDS: &[&str] =
    &["an", "every", "how", "me", "my", "our", "please", "that", "the", "what", "which", "who", "why"];
const REQUEST_METHODS: &[&str] = &["DELETE", "GET", "PATCH", "POST", "PUT"];

/// In doubt it is a query, because then the person sees the text and nothing is sent to anyone.
pub fn is_query(text: &str, engine: Engine) -> bool {
    let text = text.trim();
    match engine {
        Engine::MongoDb => text.starts_with('{'),
        Engine::Qdrant | Engine::Elasticsearch => {
            let mut words = text.split_whitespace();
            words.next().is_some_and(|method| REQUEST_METHODS.contains(&method.to_uppercase().as_str()))
                && words.next().is_some_and(|path| path.starts_with('/'))
        }
        // shortcut: a command in small letters counts as a question, use the command list of the guard if that hurts
        Engine::Redis => {
            let command = text.split_whitespace().next().unwrap_or_default();
            !command.is_empty() && command.chars().all(|letter| letter.is_ascii_uppercase() || letter == '.')
        }
        _ => is_sql(text, engine),
    }
}

fn is_sql(text: &str, engine: Engine) -> bool {
    let words = words_of_code(text, engine);
    let Some(first) = words.first() else {
        // Only a comment is something for the editor.
        return !text.is_empty();
    };
    FIRST_WORDS.contains(&first.as_str())
        && !text.ends_with('?')
        && !words.iter().any(|word| SENTENCE_WORDS.contains(&word.as_str()))
}

/// In small letters, without values, quoted names and comments.
fn words_of_code(text: &str, engine: Engine) -> Vec<String> {
    let mut words = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let (part, range) = part_at(text, start, engine);
        start = range.end;
        let word = &text[range];
        if part == Part::Code && word.starts_with(is_word_character) {
            words.push(word.to_lowercase());
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_is_told_from_a_question() {
        let is_sql = |text| is_query(text, Engine::Postgres);
        for query in [
            "select * from orders",
            "  -- the best ones\nSELECT 1",
            "(select 1) union (select 2)",
            "with totals as (select 1) select * from totals",
            "show search_path",
            "update orders set note = 'for the boss' where id = 1",
        ] {
            assert!(is_sql(query), "{query}");
        }
        for question in [
            "show me the latest orders",
            "Delete the orders without a customer",
            "which customers never paid",
            "select customers from Berlin?",
            "En çok satan ürünler",
            "",
        ] {
            assert!(!is_sql(question), "{question}");
        }
    }

    #[test]
    fn other_engines_have_their_own_form() {
        assert!(is_query("HGETALL user:1", Engine::Redis));
        assert!(!is_query("Get all users", Engine::Redis));
        assert!(is_query("GET /collections", Engine::Qdrant));
        assert!(!is_query("get all collections", Engine::Qdrant));
        assert!(is_query("select * from system.local", Engine::Cassandra));
        assert!(is_query(r#"{"find": "users"}"#, Engine::MongoDb));
        assert!(!is_query("find all users", Engine::MongoDb));
    }
}
