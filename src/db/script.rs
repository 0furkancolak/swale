//! What a typed script does, as far as its words tell. The server decides whether it may write. This only finds
//! scripts that would lift that protection, and says which statements change rows.

use super::Engine;

/// The words and commas of each statement in capitals, without strings, quoted names and comments.
pub fn statements(script: &str, engine: Engine) -> Vec<Vec<String>> {
    let mut statements = vec![Vec::new()];
    let mut rest = script;
    let is_mysql = engine == Engine::MySql;
    while let Some(character) = rest.chars().next() {
        if rest.starts_with("--") || (is_mysql && character == '#') {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
        } else if is_mysql && rest.starts_with("/*!") {
            // MySQL runs what is inside.
            rest = rest[3..].trim_start_matches(|digit: char| digit.is_ascii_digit());
        } else if rest.starts_with("/*") {
            rest = after_comment(rest);
        } else if matches!(character, '\'' | '"' | '`') {
            rest = after_quoted(rest, character, is_mysql && character != '`');
        } else if let Some(tag) = dollar_tag(rest).filter(|_| !is_mysql) {
            let content = &rest[tag.len()..];
            rest = content.find(tag).map_or("", |end| &content[end + tag.len()..]);
        } else if is_word_character(character) {
            let after = rest.trim_start_matches(is_word_character);
            let word = rest[..rest.len() - after.len()].to_uppercase();
            // Only in these strings does PostgreSQL read a backslash as an escape.
            if word == "E" && after.starts_with('\'') && !is_mysql {
                rest = after_quoted(after, '\'', true);
                continue;
            }
            if let Some(statement) = statements.last_mut() {
                statement.push(word);
            }
            rest = after;
        } else {
            match character {
                ';' => statements.push(Vec::new()),
                ',' => {
                    if let Some(statement) = statements.last_mut() {
                        statement.push(",".into());
                    }
                }
                _ => {}
            }
            rest = &rest[character.len_utf8()..];
        }
    }
    statements.retain(|statement| !statement.is_empty());
    statements
}

/// Whether the script tries to leave the read-only session, which only the button for changes may do.
pub fn lifts_protection(script: &str, engine: Engine) -> bool {
    const LIFTING: [[&str; 2]; 3] = [["READ", "WRITE"], ["RESET", "ALL"], ["DISCARD", "ALL"]];
    let lowercase = script.to_lowercase();
    // The name of the setting can also stand in a string, or be put together in one.
    ["read_only", "set_config"].iter().any(|name| lowercase.contains(name))
        || statements(script, engine)
            .iter()
            .any(|words| words.windows(2).any(|pair| LIFTING.iter().any(|lifting| pair == *lifting)))
}

/// Whether the count that the server gives for this statement is a count of changed rows.
pub fn counts_changed_rows(statement: &[String], returned_rows: bool) -> bool {
    match statement.first().map(String::as_str) {
        Some("INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE") => true,
        // The count of a WITH that returns rows can be that of its SELECT.
        Some("WITH") => !returned_rows,
        _ => false,
    }
}

/// Whether nothing of the script stays when it fails halfway.
pub fn is_undone_on_failure(script: &str, engine: Engine) -> bool {
    /// They end the transaction around the script themselves, or run outside of one.
    const LEAVING: [&str; 9] =
        ["BEGIN", "START", "COMMIT", "END", "ROLLBACK", "CALL", "DO", "VACUUM", "CONCURRENTLY"];
    // MySQL saves after each statement, and the HTTP engines and Redis have nothing to go back to.
    engine == Engine::Postgres
        && !statements(script, engine).iter().flatten().any(|word| LEAVING.contains(&word.as_str()))
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Skips a comment and the ones inside it.
fn after_comment(text: &str) -> &str {
    let mut depth = 0;
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(inside) = rest.strip_prefix("/*") {
            depth += 1;
            rest = inside;
        } else if let Some(outside) = rest.strip_prefix("*/") {
            depth -= 1;
            rest = outside;
            if depth == 0 {
                break;
            }
        } else {
            rest = &rest[rest.chars().next().map_or(0, char::len_utf8)..];
        }
    }
    rest
}

fn after_quoted(text: &str, quote: char, has_escapes: bool) -> &str {
    let mut characters = text[1..].chars();
    while let Some(character) = characters.next() {
        if character == '\\' && has_escapes {
            characters.next();
        } else if character == quote {
            // A doubled quote opens again at once, which gives the same words.
            break;
        }
    }
    characters.as_str()
}

/// `$$` or `$name$` at the start of the text.
fn dollar_tag(text: &str) -> Option<&str> {
    let inside = text.strip_prefix('$')?;
    let name_length = inside.find('$')?;
    let name = &inside[..name_length];
    let is_name =
        name.chars().all(is_word_character) && !name.starts_with(|first: char| first.is_ascii_digit());
    is_name.then(|| &text[..name_length + 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_words(script: &str, engine: Engine) -> Vec<String> {
        statements(script, engine).into_iter().map(|words| words[0].clone()).collect()
    }

    #[test]
    fn finds_statements_between_strings_and_comments() {
        let script = r#"select 'a;b''c;d\' ; /* x /* ; */ delete */ update "t;" set a = E'\';x'; -- ; drop
            do $f$ begin; delete $f$; ;"#;
        assert_eq!(first_words(script, Engine::Postgres), ["SELECT", "UPDATE", "DO"]);
        let script = "select 'it\\'s; x' # ; drop\n; delete from `a;b`";
        assert_eq!(first_words(script, Engine::MySql), ["SELECT", "DELETE"]);
    }

    #[test]
    fn notices_every_way_out_of_the_read_only_session() {
        for script in [
            "begin read /* x */ write; delete from t",
            "SET default_transaction_read_only = off",
            "select set_config('transaction_read_only', 'off', false)",
            "select set_config('default_transaction_read' || '_only', 'off', false)",
            "reset all",
            "DISCARD ALL",
        ] {
            assert!(lifts_protection(script, Engine::Postgres), "{script}");
        }
        assert!(lifts_protection("/*!50000 START TRANSACTION READ WRITE */", Engine::MySql));
        assert!(!lifts_protection("select 'read write' as read, write from t", Engine::Postgres));
        assert!(!lifts_protection("delete from t", Engine::Postgres), "the server refuses this one");
    }

    #[test]
    fn a_script_that_ends_its_transaction_is_not_undone() {
        assert!(is_undone_on_failure("update t set a = 1; delete from t", Engine::Postgres));
        assert!(!is_undone_on_failure("update t set a = 1; commit; delete from t", Engine::Postgres));
        assert!(!is_undone_on_failure("update t set a = 1; delete from t", Engine::MySql));
    }

    #[test]
    fn a_select_never_counts_as_changed_rows() {
        let counts = |script: &str, returned_rows| {
            counts_changed_rows(&statements(script, Engine::Postgres)[0], returned_rows)
        };
        assert!(counts("update t set a = 1 returning a", true));
        assert!(counts("with x as (select 1) delete from t", false));
        assert!(!counts("with x as (delete from t returning a) select a from x", true));
        assert!(!counts("select a from t", true));
        assert!(!counts("create table t (a int)", false));
    }
}
