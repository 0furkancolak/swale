//! Splits SQL into words the way the server does. Where that depends on a setting, or the text is odd in any other
//! way, there is no answer, and the statement then counts as destructive.

use super::classify::words_of_cql;
use crate::db::Engine;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    /// A keyword or name without quotes, in capitals.
    Word(String),
    /// A quoted name, as it is written between the quotes.
    Name(String),
    Text,
    Number,
    Symbol(char),
}

impl Token {
    pub fn is_word(&self, word: &str) -> bool {
        matches!(self, Self::Word(own) if own == word)
    }

    pub fn is(&self, symbol: char) -> bool {
        *self == Self::Symbol(symbol)
    }
}

/// The statements of a text without comments, each as its tokens. None when the server may read it differently.
pub fn statements(engine: Engine, text: &str) -> Option<Vec<Vec<Token>>> {
    let mut statements = vec![Vec::new()];
    let tokens = Reader { engine, rest: text }.read_all()?;
    for (token, _) in tokens {
        if token.is(';') {
            statements.push(Vec::new());
        } else {
            statements.last_mut()?.push(token);
        }
    }
    statements.retain(|statement| !statement.is_empty());
    Some(statements)
}

/// Each token of a text with the part it was read from. None when the server may read it differently.
pub fn read_tokens(engine: Engine, text: &str) -> Option<Vec<(Token, &str)>> {
    Reader { engine, rest: text }.read_all()
}

struct Reader<'a> {
    engine: Engine,
    rest: &'a str,
}

impl<'a> Reader<'a> {
    /// Each token with the text it was read from.
    fn read_all(mut self) -> Option<Vec<(Token, &'a str)>> {
        // Servers disagree on whether a lone carriage return ends a comment, and some stop at a zero.
        if self.rest.contains('\0') || self.rest.replace("\r\n", "").contains('\r') {
            return None;
        }
        let mut tokens = Vec::new();
        while let Some(first) = self.rest.chars().next() {
            if first.is_ascii_whitespace() || first == '\u{b}' {
                self.skip(1);
            } else if self.is_at_line_comment()? {
                self.rest = self.rest.find('\n').map_or("", |end| &self.rest[end..]);
            } else if self.rest.starts_with("/*") {
                self.skip_comment()?;
            } else {
                let before = self.rest;
                let token = self.read_token(first)?;
                tokens.push((token, &before[..before.len() - self.rest.len()]));
            }
        }
        Some(tokens)
    }

    fn skip(&mut self, bytes: usize) {
        self.rest = &self.rest[bytes..];
    }

    fn is_at_line_comment(&self) -> Option<bool> {
        if let Some(after) = self.rest.strip_prefix("--") {
            // In MySQL "1--1" is a sum, so the dashes need a space behind them.
            let is_comment = self.engine != Engine::MySql
                || after.is_empty()
                || after.starts_with(|next: char| next.is_ascii_whitespace() || next.is_ascii_control());
            return Some(is_comment);
        }
        let is_hash = self.rest.starts_with('#');
        match self.engine {
            Engine::MySql => Some(is_hash),
            // Some versions of ClickHouse know these comments and some do not.
            Engine::ClickHouse if is_hash || self.rest.starts_with("//") => None,
            _ => Some(false),
        }
    }

    fn skip_comment(&mut self) -> Option<()> {
        // MySQL and MariaDB run what is inside of these.
        if self.engine == Engine::MySql && (self.rest.starts_with("/*!") || self.rest.starts_with("/*M!")) {
            return None;
        }
        // A hint can change settings for its statement.
        if self.rest.starts_with("/*+") && self.rest.to_ascii_lowercase().contains("set") {
            return None;
        }
        let mut depth = 1;
        self.skip(2);
        while depth > 0 {
            let next = self.rest.find(['/', '*'])?;
            self.skip(next);
            if self.rest.starts_with("*/") {
                depth -= 1;
                self.skip(2);
            } else if self.rest.starts_with("/*") {
                // Not every server counts the comments inside a comment, so only one that surely does may have them.
                if !matches!(self.engine, Engine::Postgres | Engine::SqlServer) {
                    return None;
                }
                depth += 1;
                self.skip(2);
            } else {
                self.skip(1);
            }
        }
        Some(())
    }

    fn read_token(&mut self, first: char) -> Option<Token> {
        match first {
            '\'' => self.read_quoted('\'', false).map(|_| Token::Text),
            '"' => {
                let name = self.read_quoted('"', false)?;
                // MySQL reads these as text or as a name, depending on a setting.
                Some(if self.engine == Engine::MySql { Token::Text } else { Token::Name(name) })
            }
            '[' if matches!(self.engine, Engine::SqlServer | Engine::Sqlite) => {
                self.read_quoted(']', false).map(Token::Name)
            }
            '`' if !matches!(self.engine, Engine::Postgres | Engine::SqlServer) => {
                self.read_quoted('`', false).map(Token::Name)
            }
            '$' if matches!(self.engine, Engine::Postgres | Engine::ClickHouse) => self.read_dollar(),
            '$' => None,
            _ if first.is_ascii_digit() => self.read_number(),
            _ if is_word_character(first) => self.read_word(),
            // Outside of quotes a space like U+00A0 is a space for one server and a letter for another.
            _ if !first.is_ascii() || first.is_ascii_control() => None,
            _ => {
                self.skip(1);
                Some(Token::Symbol(first))
            }
        }
    }

    /// Old servers read `1INTO` as a number and a word, so nothing may follow a number directly.
    fn read_number(&mut self) -> Option<Token> {
        let is_hexadecimal = self.rest.starts_with("0x") || self.rest.starts_with("0X");
        let mut length = 0;
        let mut previous = ' ';
        for character in self.rest.chars() {
            let belongs = character.is_ascii_digit()
                || (is_hexadecimal && (length == 1 || character.is_ascii_hexdigit()))
                || (!is_hexadecimal && matches!(character, '.' | 'e' | 'E'))
                || (!is_hexadecimal && matches!(character, '+' | '-') && matches!(previous, 'e' | 'E'));
            if !belongs {
                break;
            }
            length += 1;
            previous = character;
        }
        self.skip(length);
        if self.rest.starts_with(is_word_character) || previous.eq_ignore_ascii_case(&'e') && !is_hexadecimal
        {
            return None;
        }
        Some(Token::Number)
    }

    fn read_word(&mut self) -> Option<Token> {
        let end = self.rest.find(|next: char| !is_word_character(next)).unwrap_or(self.rest.len());
        let word = self.rest[..end].to_uppercase();
        self.skip(end);
        if self.engine == Engine::Postgres && word == "E" && self.rest.starts_with('\'') {
            return self.read_quoted('\'', true).map(|_| Token::Text);
        }
        // `U&"d\0061t\0061"` spells a name with numbers, so it is not the name that is written here.
        if self.engine == Engine::Postgres && word == "U" && self.rest.starts_with("&\"") {
            return None;
        }
        Some(Token::Word(word))
    }

    /// Reads a string or name with its quotes. A doubled quote belongs to it.
    fn read_quoted(&mut self, quote: char, has_escapes: bool) -> Option<String> {
        let has_escapes = has_escapes
            || match self.engine {
                Engine::MySql => quote == '\'',
                Engine::ClickHouse => true,
                _ => false,
            };
        let mut characters = self.rest[1..].char_indices().peekable();
        let mut content = String::new();
        while let Some((_, character)) = characters.next() {
            let follower = characters.peek().map(|(_, next)| *next);
            if character == '\\' {
                if has_escapes {
                    content.push(characters.next()?.1);
                    continue;
                }
                // Whether the string ends here depends on a setting of these servers. The others know no escapes.
                if follower == Some(quote) && matches!(self.engine, Engine::Postgres | Engine::MySql) {
                    return None;
                }
            }
            if character == quote {
                if follower != Some(quote) {
                    let end = characters.peek().map_or(self.rest.len(), |(index, _)| index + 1);
                    self.skip(end);
                    return Some(content);
                }
                characters.next();
            }
            content.push(character);
        }
        None
    }

    /// `$1`, or a string between `$$` or `$name$`.
    fn read_dollar(&mut self) -> Option<Token> {
        let inside = &self.rest[1..];
        let end = inside.find(|next: char| !is_word_character(next) || next == '$').unwrap_or(inside.len());
        let name = &inside[..end];
        if name.starts_with(|first: char| first.is_ascii_digit()) {
            self.skip(1 + name.len());
            return Some(Token::Number);
        }
        if !inside[name.len()..].starts_with('$') {
            return None;
        }
        let tag = &self.rest[..name.len() + 2];
        let content = &self.rest[tag.len()..];
        self.rest = &content[content.find(tag)? + tag.len()..];
        Some(Token::Text)
    }
}

/// "$" is one too: PostgreSQL reads `a$b$` as a name and not as the start of a string.
fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

/// The statement as it may be written to a file: every string and number is a question mark, and comments are gone.
pub fn without_values(engine: Engine, text: &str) -> String {
    const UNREADABLE: &str = "a statement that could not be read";
    match engine {
        Engine::Redis => {
            let mut words = text.split_whitespace();
            let command = words.next().unwrap_or_default().to_uppercase();
            let is_name = command.bytes().all(|letter| letter.is_ascii_alphabetic());
            if is_name { format!("{command} with {} arguments", words.count()) } else { UNREADABLE.into() }
        }
        // The numbers of a UUID or a duration are no SQL, so only what surely holds no value is kept.
        Engine::Cassandra => {
            let words: Vec<String> = words_of_cql(text).take(2).collect();
            if words.is_empty() { UNREADABLE.into() } else { words.join(" ") }
        }
        Engine::Qdrant | Engine::Elasticsearch => {
            let address: Vec<&str> = text.split_whitespace().take(2).collect();
            address.join(" ").split('?').next().unwrap_or_default().to_owned()
        }
        Engine::MongoDb => match serde_json::from_str::<bson::Document>(text) {
            Ok(command) => match command.iter().next() {
                Some((name, bson::Bson::String(collection))) => format!("{name} {collection}"),
                Some((name, _)) => name.clone(),
                None => UNREADABLE.to_owned(),
            },
            Err(_) => UNREADABLE.to_owned(),
        },
        _ => match (Reader { engine, rest: text }).read_all() {
            Some(tokens) => without_values_in(&tokens),
            None => UNREADABLE.to_owned(),
        },
    }
}

fn without_values_in(tokens: &[(Token, &str)]) -> String {
    let mut text = String::new();
    for (index, (token, source)) in tokens.iter().enumerate() {
        let is_tight = |token: &Token| matches!(token, Token::Symbol('.' | '(' | ')' | ',' | ':' | ';'));
        let follows_tightly = index > 0 && matches!(tokens[index - 1].0, Token::Symbol('.' | '(' | ':'));
        if index > 0 && !follows_tightly && (!is_tight(token) || token.is('(')) {
            text.push(' ');
        }
        match token {
            Token::Word(_) | Token::Name(_) => text.push_str(source),
            Token::Text | Token::Number => text.push('?'),
            Token::Symbol(symbol) => text.push(*symbol),
        }
    }
    text
}
