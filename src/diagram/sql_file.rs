//! Reads the tables out of an SQL file, such as a dump, as the start of a design. Nothing in the file runs.
//!
//! shortcut: this knows CREATE TABLE, TYPE and INDEX, ALTER TABLE and COMMENT the way dumps write them, and says
//! what it left out. Use a full parser when people bring files that this cannot read.

use anyhow::{Result, bail};

use super::{
    model::{
        Action, Check, Column, Design, End, Enum, EnumValue, Index, IndexPart, IndexValue, Name, Relation,
        RelationKind, Table,
    },
    read::default_of_sql,
    sql::Dialect,
    types::counting_type,
};

pub struct FromSql {
    pub design: Design,
    /// What the design does not have, one line each.
    pub notices: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Word,
    /// A name in quotes, without them.
    Quoted(String),
    /// A string, without its quotes.
    Text(String),
    Sign(char),
}

#[derive(Clone, Debug)]
struct Token<'a> {
    kind: Kind,
    /// As it stands in the file.
    text: &'a str,
    start: usize,
}

impl Token<'_> {
    fn is_word(&self, word: &str) -> bool {
        self.kind == Kind::Word && self.text.eq_ignore_ascii_case(word)
    }

    fn end(&self) -> usize {
        self.start + self.text.len()
    }
}

pub fn read_sql(source: &str) -> Result<FromSql> {
    let is_mysql = source.contains('`');
    let mut reader = Reader { source, design: Design::default(), notices: Vec::new() };
    for statement in statements(source, is_mysql) {
        reader.read_statement(&statement);
    }
    if reader.design.tables.is_empty() {
        bail!(said!("There is no CREATE TABLE in this file that Swale can read"));
    }
    reader.finish(is_mysql);
    Ok(FromSql { design: reader.design, notices: reader.notices })
}

// Cutting

fn statements(source: &str, is_mysql: bool) -> Vec<Vec<Token<'_>>> {
    let mut statements = vec![Vec::new()];
    let mut at = 0;
    while let Some(next) = source[at..].chars().next() {
        let rest = &source[at..];
        if next.is_whitespace() {
            at += next.len_utf8();
        } else if rest.starts_with("--") || (is_mysql && next == '#') {
            at += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            at += rest.find("*/").map_or(rest.len(), |end| end + 2);
        } else if next == ';' {
            at += 1;
            let ended: &[Token] = statements.last().map(Vec::as_slice).unwrap_or_default();
            if ended.first().is_some_and(|first| first.is_word("copy")) {
                // The rows of a PostgreSQL dump follow, and are no SQL.
                at += source[at..].find("\n\\.").map_or(0, |end| end + 3);
            }
            statements.push(Vec::new());
        } else {
            let token = next_token(source, at, is_mysql);
            at = token.end();
            statements.last_mut().expect("there is always one").push(token);
        }
    }
    statements.retain(|statement| !statement.is_empty());
    statements
}

fn next_token(source: &str, start: usize, is_mysql: bool) -> Token<'_> {
    let rest = &source[start..];
    let first = rest.chars().next().expect("the caller looked");
    let (kind, length) = match first {
        '\'' => {
            let (text, length) = quoted(rest, '\'', is_mysql);
            (Kind::Text(text), length)
        }
        '"' | '`' => {
            let (name, length) = quoted(rest, first, false);
            (Kind::Quoted(name), length)
        }
        '$' if let Some((text, length)) = dollar_quoted(rest) => (Kind::Text(text), length),
        _ if is_word_character(first) => {
            (Kind::Word, rest.find(|next| !is_word_character(next)).unwrap_or(rest.len()))
        }
        _ => (Kind::Sign(first), first.len_utf8()),
    };
    Token { kind, text: &rest[..length], start }
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// What is between the quotes, and the length with them. A quote that is never closed goes to the end.
fn quoted(text: &str, quote: char, has_backslashes: bool) -> (String, usize) {
    let mut inside = String::new();
    let mut characters = text.char_indices().skip(1).peekable();
    while let Some((position, next)) = characters.next() {
        if next == '\\' && has_backslashes {
            inside.extend(characters.next().map(|(_, escaped)| escaped));
        } else if next != quote {
            inside.push(next);
        } else if characters.next_if(|(_, after)| *after == quote).is_some() {
            inside.push(quote);
        } else {
            return (inside, position + quote.len_utf8());
        }
    }
    (inside, text.len())
}

/// Such as `$body$ ... $body$`.
fn dollar_quoted(text: &str) -> Option<(String, usize)> {
    let tag_end = text[1..].find('$')? + 2;
    let tag = &text[..tag_end];
    if !tag[1..tag_end - 1].chars().all(is_word_character) {
        return None;
    }
    let inside = text[tag_end..].find(tag)?;
    Some((text[tag_end..tag_end + inside].to_owned(), tag_end + inside + tag_end))
}

// Walking over the tokens of one statement

struct Walk<'a, 'b> {
    source: &'a str,
    tokens: &'b [Token<'a>],
    at: usize,
}

/// What can follow the type or the default of a column.
const COLUMN_WORDS: [&str; 16] = [
    "not",
    "null",
    "default",
    "primary",
    "unique",
    "references",
    "check",
    "constraint",
    "auto_increment",
    "autoincrement",
    "comment",
    "collate",
    "generated",
    "on",
    "as",
    "key",
];

impl<'a> Walk<'a, '_> {
    fn peek(&self) -> Option<&Token<'a>> {
        self.tokens.get(self.at)
    }

    fn is_next(&self, words: &[&str]) -> bool {
        let next = self.tokens.get(self.at..self.at + words.len());
        next.is_some_and(|next| next.iter().zip(words).all(|(token, word)| token.is_word(word)))
    }

    fn take_words(&mut self, words: &[&str]) -> bool {
        let is_there = self.is_next(words);
        if is_there {
            self.at += words.len();
        }
        is_there
    }

    fn take_sign(&mut self, sign: char) -> bool {
        let is_there = self.peek().is_some_and(|token| token.kind == Kind::Sign(sign));
        if is_there {
            self.at += 1;
        }
        is_there
    }

    fn take_text(&mut self) -> Option<String> {
        let Kind::Text(text) = &self.peek()?.kind else { return None };
        let text = text.clone();
        self.at += 1;
        Some(text)
    }

    /// One name, in quotes or not.
    fn take_word(&mut self) -> Option<String> {
        let token = self.peek()?;
        let name = match &token.kind {
            Kind::Word => token.text.to_owned(),
            Kind::Quoted(name) => name.clone(),
            Kind::Text(_) | Kind::Sign(_) => return None,
        };
        self.at += 1;
        Some(name)
    }

    fn take_path(&mut self) -> Option<Vec<String>> {
        let mut path = vec![self.take_word()?];
        while self.take_sign('.') {
            path.push(self.take_word()?);
        }
        Some(path)
    }

    fn take_name(&mut self) -> Option<Name> {
        name_of_path(&self.take_path()?)
    }

    /// Goes over one token, or over everything in parentheses.
    fn skip(&mut self) {
        let mut depth = 0_usize;
        while let Some(token) = self.peek() {
            match token.kind {
                Kind::Sign('(') => depth += 1,
                Kind::Sign(')') => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.at += 1;
            if depth == 0 {
                return;
            }
        }
    }

    /// What is in the parentheses that start here.
    fn take_group(&mut self) -> Option<Self> {
        let start = self.at;
        if self.peek()?.kind != Kind::Sign('(') {
            return None;
        }
        self.skip();
        let inside = self.tokens.get(start + 1..self.at - 1)?;
        Some(Walk { source: self.source, tokens: inside, at: 0 })
    }

    /// The parts between the commas.
    fn parts(&mut self) -> Vec<Self> {
        let mut parts = Vec::new();
        while self.peek().is_some() {
            let start = self.at;
            while self.peek().is_some_and(|token| token.kind != Kind::Sign(',')) {
                self.skip();
            }
            parts.push(Walk { source: self.source, tokens: &self.tokens[start..self.at], at: 0 });
            self.at += 1;
        }
        parts
    }

    fn take_names(&mut self) -> Option<Vec<String>> {
        self.take_group()?.parts().iter_mut().map(Self::take_word).collect()
    }

    /// As it stands in the file.
    fn text_since(&self, start: usize) -> &'a str {
        match self.tokens.get(start..self.at) {
            Some([first, .., last]) => &self.source[first.start..last.end()],
            Some([only]) => only.text,
            _ => "",
        }
    }

    fn rest(&mut self) -> &'a str {
        let start = self.at;
        self.at = self.tokens.len();
        self.text_since(start)
    }

    /// Whether the type or the default before this is over.
    fn is_at_column_word(&self) -> bool {
        self.is_next(&["character", "set"])
            || self.peek().is_some_and(|token| COLUMN_WORDS.iter().any(|word| token.is_word(word)))
    }

    fn take_value(&mut self) -> &'a str {
        let start = self.at;
        self.skip();
        while self.peek().is_some() && !self.is_at_column_word() {
            self.skip();
        }
        self.text_since(start)
    }

    fn take_type(&mut self) -> String {
        let start = self.at;
        let path = self.take_path();
        let is_only_a_name = self.peek().is_none() || self.is_at_column_word();
        let has_quotes =
            self.tokens[start..self.at].iter().any(|token| matches!(token.kind, Kind::Quoted(_)));
        if let Some(path) = path.filter(|path| is_only_a_name && (path.len() > 1 || has_quotes)) {
            return name_of_path(&path).map(|name| name.to_string()).unwrap_or_default();
        }
        while self.peek().is_some() && !self.is_at_column_word() {
            self.skip();
        }
        let text = self.text_since(start);
        if text.contains('\'') { text.to_owned() } else { text.to_lowercase() }
    }
}

/// Without the name of the database, which some dumps put first.
fn name_of_path(path: &[String]) -> Option<Name> {
    match path {
        [.., schema, name] => Some(Name::new(schema, name)),
        [name] => Some(Name::plain(name)),
        [] => None,
    }
}

// Reading

struct Reader<'a> {
    source: &'a str,
    design: Design,
    notices: Vec<String>,
}

impl<'a> Reader<'a> {
    fn read_statement(&mut self, tokens: &[Token<'a>]) {
        let mut walk = Walk { source: self.source, tokens, at: 0 };
        let builds = tokens[0].is_word("create") || tokens[0].is_word("alter");
        let is_read = if walk.take_words(&["create"]) {
            self.read_create(&mut walk)
        } else if walk.take_words(&["alter", "table"]) {
            self.read_alter(&mut walk)
        } else {
            walk.take_words(&["comment", "on"]) && self.read_comment(&mut walk).is_some()
        };
        if !is_read && builds {
            let start: Vec<_> = tokens.iter().take(6).map(|token| token.text).collect();
            self.notices.push(tr!("Left out: %{start} …", start = start.join(" ")));
        }
    }

    fn read_create(&mut self, walk: &mut Walk<'a, '_>) -> bool {
        while ["global", "local", "temporary", "temp", "unlogged"].iter().any(|word| walk.take_words(&[word]))
        {
        }
        if walk.take_words(&["table"]) {
            return self.read_table(walk).is_some();
        }
        if walk.take_words(&["type"]) {
            return self.read_enum(walk).is_some();
        }
        let is_unique = walk.take_words(&["unique"]);
        // Databases, schemas and sequences are not drawn, and nobody misses them.
        let is_known =
            ["database", "schema", "sequence", "extension"].iter().any(|word| walk.is_next(&[word]));
        is_known || (walk.take_words(&["index"]) && self.read_index(walk, is_unique).is_some())
    }

    fn read_table(&mut self, walk: &mut Walk<'a, '_>) -> Option<()> {
        walk.take_words(&["if", "not", "exists"]);
        let mut table = Table { name: walk.take_name()?, ..Table::default() };
        for mut part in walk.take_group()?.parts() {
            if self.read_table_rule(&mut table, &mut part).is_none() {
                let mut column = Walk { source: part.source, tokens: part.tokens, at: 0 };
                self.read_column(&mut table, &mut column);
            }
        }
        while walk.peek().is_some() {
            if walk.take_words(&["comment"]) {
                walk.take_sign('=');
                table.note = walk.take_text();
            } else {
                walk.skip();
            }
        }
        self.design.tables.push(table);
        Some(())
    }

    /// A key, an index or a check of the whole table. None when it is something else, such as a column.
    fn read_table_rule(&mut self, table: &mut Table, walk: &mut Walk<'a, '_>) -> Option<()> {
        let mut name = if walk.take_words(&["constraint"]) { walk.take_word() } else { None };
        if walk.take_words(&["primary", "key"]) {
            table.primary_key = walk.take_names()?;
        } else if walk.take_words(&["foreign", "key"]) {
            // MySQL allows a name for the index here.
            if walk.peek()?.kind != Kind::Sign('(') {
                walk.take_word();
            }
            let columns = walk.take_names()?;
            self.read_reference(&table.name, columns, name, walk)?;
        } else if walk.take_words(&["check"]) {
            let expression = walk.take_group()?.rest().to_owned();
            table.checks.push(Check { name, expression });
        } else {
            let is_unique = walk.take_words(&["unique"]);
            let is_index = walk.take_words(&["key"]) || walk.take_words(&["index"]);
            if !is_unique && !is_index {
                return None;
            }
            // A column may be called key, and then a type follows instead.
            if walk.peek()?.kind != Kind::Sign('(') {
                name = walk.take_word();
            }
            let parts = index_parts(&mut walk.take_group()?);
            table.indexes.push(Index { name, parts, is_unique, ..Index::default() });
        }
        Some(())
    }

    fn read_column(&mut self, table: &mut Table, walk: &mut Walk<'a, '_>) {
        let is_other = ["fulltext", "spatial", "exclude", "like"].iter().any(|word| walk.is_next(&[word]));
        let name = walk.take_word().filter(|_| !is_other);
        let Some(name) = name else {
            self.notices.push(tr!("Left out of %{table}: %{rest}", table = table.name, rest = walk.rest()));
            return;
        };
        let written_type = walk.take_type();
        let counting = counting_type(&written_type);
        let mut column = Column {
            name: name.clone(),
            data_type: counting.map_or(written_type, str::to_owned),
            increments: counting.is_some(),
            ..Column::default()
        };
        let mut rule_name = None;
        while walk.peek().is_some() {
            if walk.take_words(&["constraint"]) {
                rule_name = walk.take_word();
            } else if walk.take_words(&["not", "null"]) {
                column.is_required = true;
            } else if walk.take_words(&["default"]) {
                let value = walk.take_value();
                column.increments |= value.to_lowercase().starts_with("nextval(");
                column.default = default_of_sql(value).filter(|_| !column.increments);
            } else if walk.take_words(&["primary", "key"]) {
                table.primary_key = vec![name.clone()];
            } else if walk.take_words(&["unique"]) {
                table.indexes.push(Index::unique_column(&name));
            } else if walk.take_words(&["auto_increment"]) || walk.take_words(&["autoincrement"]) {
                column.increments = true;
            } else if walk.is_next(&["references"]) {
                self.read_reference(&table.name, vec![name.clone()], rule_name.take(), walk);
            } else if walk.take_words(&["check"]) {
                if let Some(mut inside) = walk.take_group() {
                    let expression = inside.rest().to_owned();
                    table.checks.push(Check { name: rule_name.take(), expression });
                }
            } else if walk.take_words(&["comment"]) {
                column.note = walk.take_text();
            } else if walk.take_words(&["generated"]) {
                self.read_generated(&table.name, &mut column, walk);
            } else {
                walk.skip();
            }
        }
        table.columns.push(column);
    }

    /// Either a counter or a value that the server calculates.
    fn read_generated(&mut self, table: &Name, column: &mut Column, walk: &mut Walk<'a, '_>) {
        _ = walk.take_words(&["always"]) || walk.take_words(&["by", "default"]);
        walk.take_words(&["as"]);
        if walk.take_words(&["identity"]) {
            column.increments = true;
        } else {
            self.notices.push(tr!(
                "%{table}.%{column} is calculated, which a design does not say",
                table,
                column = column.name
            ));
        }
        walk.skip();
    }

    fn read_reference(
        &mut self,
        table: &Name,
        columns: Vec<String>,
        name: Option<String>,
        walk: &mut Walk<'a, '_>,
    ) -> Option<()> {
        if !walk.take_words(&["references"]) {
            return None;
        }
        let end = |table: Name, columns| End { table, columns, is_optional: false };
        let other = walk.take_name()?;
        // Without columns it is the key of the other table, which may come later in the file.
        let other_columns = walk.take_names().unwrap_or_default();
        let mut relation = Relation {
            name,
            from: end(table.clone(), columns),
            to: end(other, other_columns),
            kind: RelationKind::ManyToOne,
            on_delete: None,
            on_update: None,
            color: None,
            note: None,
            is_inactive: false,
        };
        loop {
            if walk.take_words(&["on", "delete"]) {
                relation.on_delete = take_action(walk);
            } else if walk.take_words(&["on", "update"]) {
                relation.on_update = take_action(walk);
            } else {
                break;
            }
        }
        self.design.relations.push(relation);
        Some(())
    }

    fn read_alter(&mut self, walk: &mut Walk<'a, '_>) -> bool {
        walk.take_words(&["if", "exists"]);
        walk.take_words(&["only"]);
        let Some(name) = walk.take_name() else { return false };
        let Some(position) = self.design.tables.iter().position(|table| table.name == name) else {
            // Of a view or a sequence.
            return walk.is_next(&["owner"]);
        };
        // Out of the list, so that reading a part can write to the rest of the design.
        let mut table = std::mem::take(&mut self.design.tables[position]);
        let is_read = walk.parts().iter_mut().all(|part| self.read_alteration(&mut table, part).is_some());
        self.design.tables[position] = table;
        is_read
    }

    fn read_alteration(&mut self, table: &mut Table, walk: &mut Walk<'a, '_>) -> Option<()> {
        if walk.take_words(&["add"]) {
            return self.read_table_rule(table, walk);
        }
        if walk.take_words(&["alter"]) || walk.take_words(&["modify"]) {
            walk.take_words(&["column"]);
            let name = walk.take_word()?;
            let change = walk.rest().to_lowercase();
            let counts = change.contains("nextval(") || change.contains(" as identity");
            let column = table.columns.iter_mut().find(|column| column.name == name)?;
            if counts || change.contains("auto_increment") {
                column.increments = true;
                return Some(());
            }
            return None;
        }
        // Whom it belongs to, and where MySQL goes on counting.
        (walk.is_next(&["owner"]) || walk.is_next(&["auto_increment"])).then_some(())
    }

    fn read_index(&mut self, walk: &mut Walk<'a, '_>, is_unique: bool) -> Option<()> {
        walk.take_words(&["concurrently"]);
        walk.take_words(&["if", "not", "exists"]);
        let name = if walk.is_next(&["on"]) { None } else { Some(walk.take_path()?.pop()?) };
        if !walk.take_words(&["on"]) {
            return None;
        }
        walk.take_words(&["only"]);
        let table = walk.take_name()?;
        let method = if walk.take_words(&["using"]) { walk.take_word() } else { None };
        let method = method.map(|method| method.to_lowercase()).filter(|method| method != "btree");
        let parts = index_parts(&mut walk.take_group()?);
        if walk.peek().is_some() {
            // Such as WHERE, without which it would be another index.
            return None;
        }
        let table = self.design.tables.iter_mut().find(|one| one.name == table)?;
        table.indexes.push(Index { name, parts, is_unique, method, note: None });
        Some(())
    }

    fn read_enum(&mut self, walk: &mut Walk<'a, '_>) -> Option<()> {
        let name = walk.take_name()?;
        if !walk.take_words(&["as", "enum"]) {
            return None;
        }
        let mut parts = walk.take_group()?.parts();
        let values = parts.iter_mut().filter_map(Walk::take_text).map(|name| EnumValue { name, note: None });
        self.design.enums.push(Enum { name, values: values.collect() });
        Some(())
    }

    fn read_comment(&mut self, walk: &mut Walk<'a, '_>) -> Option<()> {
        let is_column = walk.take_words(&["column"]);
        if !is_column && !walk.take_words(&["table"]) {
            return None;
        }
        let mut path = walk.take_path()?;
        let column = if is_column { path.pop() } else { None };
        walk.take_words(&["is"]);
        let note = walk.take_text();
        let name = name_of_path(&path)?;
        let table = self.design.tables.iter_mut().find(|table| table.name == name)?;
        match column {
            Some(column) => table.columns.iter_mut().find(|one| one.name == column)?.note = note,
            None => table.note = note,
        }
        Some(())
    }

    /// What is known only when every table was read.
    fn finish(&mut self, is_mysql: bool) {
        let Self { design, notices, .. } = self;
        let tables = &design.tables;
        let find = |name: &Name| tables.iter().find(|table| table.name == *name);
        design.relations.retain_mut(|relation| {
            let Some(other) = find(&relation.to.table) else {
                let (from, to) = (&relation.from.table, &relation.to.table);
                notices.push(tr!(
                    "The relation from %{from} leads to %{to}, which is not in the file",
                    from,
                    to
                ));
                return false;
            };
            if relation.to.columns.is_empty() {
                relation.to.columns.clone_from(&other.primary_key);
            }
            let from = &relation.from;
            let is_unique = find(&from.table).is_some_and(|table| match from.columns.as_slice() {
                [only] => table.is_unique(only),
                columns => table.primary_key == columns,
            });
            if is_unique {
                relation.kind = RelationKind::OneToOne;
            }
            true
        });
        let is_sqlite = self.source.to_lowercase().contains("autoincrement");
        let dialect = match (is_mysql, is_sqlite) {
            (true, _) => Dialect::MySql,
            (_, true) => Dialect::Sqlite,
            _ => Dialect::Postgres,
        };
        self.design.database_type = Some(dialect.label().to_owned());
    }
}

fn take_action(walk: &mut Walk<'_, '_>) -> Option<Action> {
    Action::ALL.into_iter().find(|action| walk.take_words(&action.words().split(' ').collect::<Vec<_>>()))
}

fn index_parts(inside: &mut Walk<'_, '_>) -> Vec<IndexPart> {
    inside.parts().iter_mut().map(index_part).collect()
}

fn index_part(walk: &mut Walk<'_, '_>) -> IndexPart {
    let is_descending = walk.tokens.iter().any(|token| token.is_word("desc"));
    let column = walk.take_word();
    // MySQL writes how many letters it looks at behind the column.
    let is_length = |inside: Walk| inside.tokens.iter().all(|token| token.text.parse::<u32>().is_ok());
    let is_column = walk.peek().is_none_or(|next| next.kind != Kind::Sign('(')) || {
        walk.take_group().is_some_and(is_length)
    };
    let is_plain = is_column && walk.peek().is_none_or(|next| next.kind == Kind::Word);
    let value = match column.filter(|_| is_plain) {
        Some(column) => IndexValue::Column(column),
        None => {
            walk.at = walk.tokens.len();
            let ends_with_order =
                walk.tokens.last().is_some_and(|last| last.is_word("desc") || last.is_word("asc"));
            walk.at -= usize::from(ends_with_order);
            let text = walk.text_since(0);
            let inside = text.strip_prefix('(').and_then(|text| text.strip_suffix(')'));
            IndexValue::Expression(inside.unwrap_or(text).to_owned())
        }
    };
    IndexPart { value, is_descending }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::{
        changes::{compare, create_all},
        dbml,
    };

    const POSTGRES_DUMP: &str = r#"
SET client_encoding = 'UTF8';
CREATE TYPE public."Mood" AS ENUM ('happy', 'it''s; fine');
CREATE TABLE public.users (
    id bigint NOT NULL,
    email character varying(200) DEFAULT 'a, b'::character varying NOT NULL, -- a comment, with a comma
    mood public."Mood",
    made timestamp with time zone DEFAULT now(),
    CONSTRAINT has_at CHECK (((email)::text ~~ '%@%'::text))
);
ALTER TABLE public.users OWNER TO someone;
CREATE SEQUENCE public.users_id_seq START WITH 1;
ALTER TABLE ONLY public.users ALTER COLUMN id SET DEFAULT nextval('public.users_id_seq'::regclass);
CREATE TABLE public.orders (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, user_id bigint);
COPY public.users (id, email) FROM stdin;
1	CREATE TABLE fake (id int);
\.
ALTER TABLE ONLY public.users ADD CONSTRAINT users_pkey PRIMARY KEY (id);
CREATE INDEX by_mail ON public.users USING btree (lower((email)::text), made DESC);
CREATE INDEX some ON public.users USING btree (made) WHERE (id > 5);
CREATE FUNCTION public.f() RETURNS int AS $body$ BEGIN; CREATE TABLE no (id int); END $body$ LANGUAGE plpgsql;
ALTER TABLE ONLY public.orders ADD CONSTRAINT o_u FOREIGN KEY (user_id) REFERENCES public.users(id) ON DELETE SET NULL;
COMMENT ON COLUMN public.users.email IS 'Where we write to';
"#;

    #[test]
    fn a_postgres_dump_becomes_a_design() {
        let FromSql { design, notices } = read_sql(POSTGRES_DUMP).unwrap();
        let names: Vec<_> = design.tables.iter().map(|table| table.name.to_string()).collect();
        assert_eq!(names, ["users", "orders"]);
        let users = &design.tables[0];
        let types: Vec<_> = users.columns.iter().map(|column| column.data_type.as_str()).collect();
        assert_eq!(types, ["bigint", "character varying(200)", "Mood", "timestamp with time zone"]);
        assert!(users.columns[0].increments && users.primary_key == ["id"]);
        assert_eq!(users.columns[1].default, default_of_sql("'a, b'"));
        assert!(users.columns[1].is_required);
        assert_eq!(users.columns[1].note.as_deref(), Some("Where we write to"));
        assert_eq!(users.checks[0].expression, "((email)::text ~~ '%@%'::text)");
        assert_eq!(users.indexes.len(), 1);
        assert_eq!(users.indexes[0].parts[0].value, IndexValue::Expression("lower((email)::text)".into()));
        assert!(users.indexes[0].parts[1].is_descending);
        assert_eq!(design.enums[0].values[1].name, "it's; fine");
        assert!(design.tables[1].columns[0].increments);
        assert_eq!(design.relations[0].on_delete, Some(Action::SetNull));
        assert_eq!(notices.len(), 2, "{notices:?}");
    }

    #[test]
    fn a_mysql_dump_becomes_a_design() {
        let dump = r"
/*!40101 SET NAMES utf8 */;
CREATE TABLE `users` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `key` varchar(20) CHARACTER SET ascii COLLATE ascii_bin DEFAULT NULL COMMENT 'it\'s one',
  `state` enum('on','off') NOT NULL DEFAULT 'on',
  PRIMARY KEY (`id`),
  UNIQUE KEY `by_key` (`key`(10))
) ENGINE=InnoDB AUTO_INCREMENT=5 COMMENT='People';
INSERT INTO `users` VALUES (1,'a;b','on');
CREATE TABLE `pets` (`user_id` int unsigned NOT NULL, KEY `u` (`user_id`),
  CONSTRAINT `owner` FOREIGN KEY (`user_id`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE NO ACTION);";
        let FromSql { design, notices } = read_sql(dump).unwrap();
        assert_eq!(notices, [""; 0]);
        assert_eq!(design.database_type.as_deref(), Some("MySQL"));
        let users = &design.tables[0];
        assert_eq!(users.note.as_deref(), Some("People"));
        let types: Vec<_> = users.columns.iter().map(|column| column.data_type.as_str()).collect();
        assert_eq!(types, ["int unsigned", "varchar(20)", "enum('on','off')"]);
        assert!(users.columns[0].increments && users.columns[1].default.is_none());
        assert_eq!(users.columns[1].note.as_deref(), Some("it's one"));
        assert_eq!(users.indexes[0].only_column(), Some("key"));
        let relation = &design.relations[0];
        assert_eq!((relation.on_delete, relation.on_update), (Some(Action::Cascade), Some(Action::NoAction)));
    }

    #[test]
    fn what_swale_writes_it_reads_again() {
        let text =
            "Table a {\n id bigint [pk, increment]\n name varchar(20) [not null, unique, default: 'x']\n}
            Table b {\n a_id bigint [pk, ref: - a.id]\n note text\n checks {\n  `a_id > 0`\n }\n}";
        let design = dbml::read(text).unwrap().design;
        for dialect in Dialect::ALL {
            let sql = create_all(&design, dialect).unwrap().join(";\n");
            let again = read_sql(&sql).unwrap();
            assert_eq!(again.notices, [""; 0], "{sql}");
            // Through DBML, which is where it goes in the app.
            let again = dbml::read(&dbml::write(&again.design)).unwrap().design;
            let difference = compare(&design, &again, dialect, &[]).unwrap();
            let titles: Vec<_> = difference.steps.iter().map(|step| &step.title).collect();
            assert!(titles.is_empty(), "{dialect:?}: {titles:?}\n{sql}");
        }
    }

    #[test]
    fn a_file_without_tables_is_refused_and_a_broken_one_does_not_crash() {
        assert!(read_sql("SELECT 1; -- CREATE TABLE a (id int)").is_err());
        for broken in
            ["CREATE TABLE", "CREATE TABLE a (", "CREATE TABLE a (id int", "'", "$a$", "CREATE TABLE a ()"]
        {
            _ = read_sql(broken);
        }
    }
}
