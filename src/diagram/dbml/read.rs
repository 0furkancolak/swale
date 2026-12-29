//! Reads DBML. The text is first taken apart as it is written, then partials, aliases and relations are resolved.

use std::collections::{HashMap, HashSet};

use super::{
    Place, Problem, Reading,
    tokens::{Kind, Token, cut},
};
use crate::diagram::model::{
    Action, Check, Column, DefaultValue, Design, End, Enum, EnumValue, Group, Index, IndexPart, IndexValue,
    Name, Relation, RelationKind, Table,
};

type Read<T> = Result<T, Problem>;

pub fn read(source: &str) -> Read<Reading> {
    let mut parser = Parser { tokens: cut(source)?, at: 0, source, written: Written::default() };
    parser.read_file()?;
    resolve(parser.written)
}

fn problem<T>(line: usize, message: impl Into<String>) -> Read<T> {
    Err(Problem { line, message: message.into() })
}

/// The file as it is written.
#[derive(Default)]
struct Written {
    design: Design,
    tables: Vec<WrittenTable>,
    partials: Vec<WrittenTable>,
    enums: Vec<(Enum, Option<String>)>,
    relations: Vec<WrittenRelation>,
    /// The members with the line each is on.
    groups: Vec<(Group, Vec<(Path, usize)>)>,
    notices: Vec<Problem>,
}

struct WrittenTable {
    line: usize,
    /// Its columns are empty until partials are filled in.
    table: Table,
    body: Vec<BodyPart>,
    place: Place,
}

#[derive(Clone)]
enum BodyPart {
    Column(WrittenColumn),
    /// The name of a partial, and the line it is used on.
    Partial(String, usize),
}

#[derive(Clone)]
struct WrittenColumn {
    line: usize,
    column: Column,
    /// The type as names, when it could be an enum.
    type_path: Option<Path>,
    is_primary_key: bool,
    is_unique: bool,
    checks: Vec<Check>,
    relations: Vec<InlineRelation>,
}

/// Up to schema and name, from the text `schema.name`.
type Path = Vec<String>;

#[derive(Clone)]
struct InlineRelation {
    line: usize,
    operator: Operator,
    other: WrittenEnd,
}

struct WrittenRelation {
    line: usize,
    left: WrittenEnd,
    operator: Operator,
    right: WrittenEnd,
    /// A one to one relation has its foreign key on the right in a Ref, and on the column in an inline one.
    is_inline: bool,
    relation_settings: RelationSettings,
}

#[derive(Default)]
struct RelationSettings {
    name: Option<String>,
    on_delete: Option<Action>,
    on_update: Option<Action>,
    color: Option<String>,
    note: Option<String>,
    is_inactive: bool,
}

#[derive(Clone)]
struct WrittenEnd {
    table: Path,
    columns: Vec<String>,
}

#[derive(Clone, Copy)]
struct Operator {
    sign: OperatorSign,
    is_left_optional: bool,
    is_right_optional: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OperatorSign {
    ManyToOne,
    OneToMany,
    OneToOne,
    ManyToMany,
}

/// One entry between square brackets.
struct Setting {
    line: usize,
    /// In lower case, with one space between words.
    key: String,
    value: SettingValue,
}

enum SettingValue {
    None,
    Text(String),
    /// A number, or words without quotes.
    Plain(String),
    Expression(String),
    Relation(Operator, WrittenEnd),
}

impl Setting {
    fn text(self) -> Read<String> {
        match self.value {
            SettingValue::Text(text) | SettingValue::Plain(text) => Ok(text),
            _ => problem(self.line, tr!("%{key} needs a text in quotes", key = self.key)),
        }
    }
}

struct Parser<'a> {
    tokens: Vec<Token>,
    at: usize,
    source: &'a str,
    written: Written,
}

impl Parser<'_> {
    // Moving through the tokens

    fn token(&self) -> &Token {
        &self.tokens[self.at]
    }

    fn kind(&self) -> &Kind {
        &self.token().kind
    }

    /// The token after this one. The last token is always the end.
    fn following(&self) -> &Kind {
        &self.tokens[(self.at + 1).min(self.tokens.len() - 1)].kind
    }

    fn line(&self) -> usize {
        self.token().line
    }

    fn advance(&mut self) {
        self.at = (self.at + 1).min(self.tokens.len() - 1);
    }

    fn previous_end(&self) -> usize {
        self.at.checked_sub(1).map_or(0, |previous| self.tokens[previous].range.end)
    }

    fn is_sign(&self, sign: char) -> bool {
        *self.kind() == Kind::Sign(sign)
    }

    fn take_sign(&mut self, sign: char) -> bool {
        let is_here = self.is_sign(sign);
        if is_here {
            self.advance();
        }
        is_here
    }

    fn expect_sign(&mut self, sign: char, context: &str) -> Read<()> {
        if self.take_sign(sign) {
            return Ok(());
        }
        problem(
            self.line(),
            tr!("Expected %{sign} %{context}, found %{describe}", sign, context, describe = self.describe()),
        )
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.kind(), Kind::Word(found) if found.eq_ignore_ascii_case(word))
    }

    fn skip_new_lines(&mut self) {
        while *self.kind() == Kind::NewLine {
            self.advance();
        }
    }

    fn describe(&self) -> String {
        match self.kind() {
            Kind::NewLine => tr!("the end of the line"),
            Kind::End => tr!("the end of the file"),
            _ => self.source[self.token().range.clone()].chars().take(40).collect(),
        }
    }

    fn unexpected<T>(&self, expected: &str) -> Read<T> {
        problem(
            self.line(),
            tr!("Expected %{expected}, found %{describe}", expected, describe = self.describe()),
        )
    }

    fn end_of_line(&mut self) -> Read<()> {
        if matches!(self.kind(), Kind::NewLine | Kind::End) || self.is_sign('}') {
            return Ok(());
        }
        self.unexpected(&tr!("a new line"))
    }

    fn name(&mut self, what: &str) -> Read<String> {
        let name = match self.kind() {
            Kind::Word(name) | Kind::Quoted(name) if !name.is_empty() => name.clone(),
            _ => return self.unexpected(what),
        };
        self.advance();
        Ok(name)
    }

    fn path(&mut self, what: &str) -> Read<Path> {
        let line = self.line();
        let mut path = vec![self.name(what)?];
        while self.take_sign('.') {
            path.push(self.name(what)?);
        }
        if path.len() > 2 {
            return problem(line, tr!("A name has at most a schema in front of it"));
        }
        Ok(path)
    }

    fn text(&mut self, what: &str) -> Read<String> {
        let Kind::Text(text) = self.kind() else { return self.unexpected(what) };
        let text = text.clone();
        self.advance();
        Ok(text)
    }

    fn open_block(&mut self, context: &str) -> Read<()> {
        self.skip_new_lines();
        self.expect_sign('{', context)
    }

    /// Whether another entry follows in this block.
    fn has_entry(&mut self, block_line: usize) -> Read<bool> {
        self.skip_new_lines();
        if self.take_sign('}') {
            return Ok(false);
        }
        if *self.kind() == Kind::End {
            return problem(block_line, tr!("This block is not closed with }"));
        }
        Ok(true)
    }

    // The file

    fn read_file(&mut self) -> Read<()> {
        loop {
            self.skip_new_lines();
            let line = self.line();
            let start = self.token().range.start;
            let keyword = match self.kind() {
                Kind::End => return Ok(()),
                Kind::Word(word) => word.to_ascii_lowercase(),
                _ => return self.unexpected(&tr!("Table, Ref, Enum or another block")),
            };
            self.advance();
            match keyword.as_str() {
                "table" => {
                    let table = self.table(line, start)?;
                    self.written.tables.push(table);
                }
                "tablepartial" => {
                    let partial = self.table(line, start)?;
                    self.written.partials.push(partial);
                }
                "project" => self.project(line)?,
                "enum" => self.enumeration(line)?,
                "ref" => self.reference(line)?,
                "tablegroup" => self.group(line)?,
                "note" => self.skip_block(line, &tr!("Sticky notes are not drawn"))?,
                "records" => self.skip_block(line, &tr!("Records are not read: a design has no rows"))?,
                "diagramview" => self.skip_block(line, &tr!("Diagram views are not used"))?,
                "metadata" => self.skip_block(line, &tr!("Metadata is not used"))?,
                "dep" => {
                    self.skip_dependency();
                    self.notice(line, tr!("Dependencies are not drawn"));
                }
                "use" | "reuse" | "import" => {
                    self.skip_import();
                    self.notice(line, tr!("Other files are not read"));
                }
                _ => {
                    return problem(line, tr!("%{keyword} does not start a block that Swale knows", keyword));
                }
            }
        }
    }

    fn notice(&mut self, line: usize, message: impl Into<String>) {
        self.written.notices.push(Problem { line, message: message.into() });
    }

    /// Everything up to the brace that closes the next block.
    fn skip_block(&mut self, line: usize, reason: &str) -> Read<()> {
        let mut depth = 0_usize;
        loop {
            match self.kind() {
                Kind::End => return problem(line, tr!("This block is not closed with }")),
                Kind::Sign('{') => depth += 1,
                Kind::Sign('}') if depth <= 1 => {
                    self.advance();
                    self.notice(line, reason);
                    return Ok(());
                }
                Kind::Sign('}') => depth -= 1,
                _ => {}
            }
            self.advance();
        }
    }

    /// Either one line, or a block when a brace comes before the line ends.
    fn skip_dependency(&mut self) {
        let mut depth = 0_usize;
        loop {
            match self.kind() {
                Kind::End => return,
                Kind::NewLine if depth == 0 => return,
                Kind::Sign('{') => depth += 1,
                Kind::Sign('}') => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.advance();
        }
    }

    /// Up to the path of the file.
    fn skip_import(&mut self) {
        while !matches!(self.kind(), Kind::End | Kind::Text(_)) {
            self.advance();
        }
        self.advance();
    }

    fn project(&mut self, line: usize) -> Read<()> {
        if !self.is_sign('{') {
            self.written.design.name = Some(self.name(&tr!("the name of the project"))?);
        }
        self.open_block(&tr!("after Project"))?;
        while self.has_entry(line)? {
            if self.is_word("note") {
                self.written.design.note = Some(self.note()?);
                continue;
            }
            let key = self.name(&tr!("a setting"))?;
            self.expect_sign(':', &tr!("after the name of the setting"))?;
            let value = self.text(&tr!("a text in quotes"))?;
            if key.eq_ignore_ascii_case("database_type") {
                self.written.design.database_type = Some(value);
            }
        }
        Ok(())
    }

    /// `Note: 'text'` or `Note { 'text' }`, starting at the word.
    fn note(&mut self) -> Read<String> {
        let line = self.line();
        self.advance();
        if self.take_sign(':') {
            self.skip_new_lines();
            return self.text(&tr!("a text in quotes"));
        }
        self.expect_sign('{', &tr!("or : after Note"))?;
        self.skip_new_lines();
        let text = self.text(&tr!("a text in quotes"))?;
        if self.has_entry(line)? {
            return self.unexpected("}");
        }
        Ok(text)
    }

    /// Whether this word starts a note and is not the name of a column.
    fn is_note(&self) -> bool {
        self.is_word("note") && matches!(self.following(), Kind::Sign(':' | '{'))
    }

    fn enumeration(&mut self, line: usize) -> Read<()> {
        let name = name_of(self.path(&tr!("the name of the enum"))?);
        let alias = self.alias()?;
        self.open_block(&tr!("after the name of the enum"))?;
        let mut values: Vec<EnumValue> = Vec::new();
        while self.has_entry(line)? {
            let value_line = self.line();
            let mut value = EnumValue { name: self.enum_value()?, note: None };
            for setting in self.settings()? {
                match setting.key.as_str() {
                    "note" => value.note = Some(setting.text()?),
                    _ => self.unknown_setting(&setting),
                }
            }
            if values.iter().any(|known| known.name == value.name) {
                return problem(value_line, tr!("%{name} has %{value} twice", name, value = value.name));
            }
            values.push(value);
            self.end_of_line()?;
        }
        self.written.enums.push((Enum { name, values }, alias));
        Ok(())
    }

    fn enum_value(&mut self) -> Read<String> {
        if let Kind::Number(number) = self.kind() {
            let number = number.clone();
            self.advance();
            return Ok(number);
        }
        self.name(&tr!("a value"))
    }

    fn alias(&mut self) -> Read<Option<String>> {
        if !self.is_word("as") {
            return Ok(None);
        }
        self.advance();
        self.name(&tr!("a short name after as")).map(Some)
    }

    fn group(&mut self, line: usize) -> Read<()> {
        let mut group = Group { name: self.name(&tr!("the name of the group"))?, ..Group::default() };
        for setting in self.settings()? {
            match setting.key.as_str() {
                "note" => group.note = Some(setting.text()?),
                "color" => group.color = Some(setting.text()?),
                _ => self.unknown_setting(&setting),
            }
        }
        self.open_block(&tr!("after the name of the group"))?;
        let mut members = Vec::new();
        while self.has_entry(line)? {
            if self.is_note() {
                group.note = Some(self.note()?);
                continue;
            }
            let member_line = self.line();
            members.push((self.path(&tr!("the name of a table"))?, member_line));
        }
        self.written.groups.push((group, members));
        Ok(())
    }

    // Tables

    fn table(&mut self, line: usize, start: usize) -> Read<WrittenTable> {
        let mut table =
            Table { name: name_of(self.path(&tr!("the name of the table"))?), ..Table::default() };
        table.alias = self.alias()?;
        self.skip_new_lines();
        for setting in self.settings()? {
            match setting.key.as_str() {
                "note" => table.note = Some(setting.text()?),
                "headercolor" => table.color = Some(setting.text()?),
                _ => self.unknown_setting(&setting),
            }
        }
        self.open_block(&tr!("after the name of the table"))?;
        let mut columns_end = self.previous_end();
        let mut body = Vec::new();
        while self.has_entry(line)? {
            let entry_line = self.line();
            let opens_block = *self.following() == Kind::Sign('{');
            if self.is_note() {
                table.note = Some(self.note()?);
            } else if opens_block && self.is_word("indexes") {
                self.advance();
                self.indexes(&mut table)?;
            } else if opens_block && self.is_word("checks") {
                self.advance();
                self.checks(&mut table)?;
            } else if self.is_word("records") && matches!(self.following(), Kind::Sign('{' | '(' | '[')) {
                self.skip_block(entry_line, &tr!("Records are not read: a design has no rows"))?;
            } else if self.take_sign('~') {
                body.push(BodyPart::Partial(self.name(&tr!("the name of a partial"))?, entry_line));
                columns_end = self.previous_end();
            } else {
                body.push(BodyPart::Column(self.column()?));
                columns_end = self.previous_end();
                self.end_of_line()?;
            }
        }
        let place = Place { range: start..self.previous_end(), columns_end: self.line_end(columns_end) };
        Ok(WrittenTable { line, table, body, place })
    }

    /// After a comment that ends the same line, or right here when something else follows.
    fn line_end(&self, from: usize) -> usize {
        let rest = &self.source[from..];
        let line = rest.split('\n').next().unwrap_or_default();
        let is_free = line.trim().is_empty() || line.trim_start().starts_with("//");
        if is_free { from + line.trim_end().len() } else { from }
    }

    fn column(&mut self) -> Read<WrittenColumn> {
        let line = self.line();
        let name = self.name(&tr!("a column, indexes, checks or Note"))?;
        let (data_type, type_path) = self.data_type(&name)?;
        let mut column = WrittenColumn {
            line,
            column: Column { name, data_type, ..Column::default() },
            type_path,
            is_primary_key: false,
            is_unique: false,
            checks: Vec::new(),
            relations: Vec::new(),
        };
        // The oldest DBML put these without brackets.
        if self.is_word("pk") {
            self.advance();
            column.is_primary_key = true;
        }
        for setting in self.settings()? {
            self.apply_column_setting(&mut column, setting)?;
        }
        Ok(column)
    }

    fn apply_column_setting(&mut self, column: &mut WrittenColumn, setting: Setting) -> Read<()> {
        let line = setting.line;
        match setting.key.as_str() {
            "pk" | "primary key" => column.is_primary_key = true,
            "unique" => column.is_unique = true,
            "increment" => column.column.increments = true,
            "not null" => column.column.is_required = true,
            "null" => column.column.is_required = false,
            "note" => column.column.note = Some(setting.text()?),
            "default" => {
                column.column.default = Some(match setting.value {
                    SettingValue::Text(text) => DefaultValue::Text(text),
                    SettingValue::Expression(expression) => DefaultValue::Expression(expression),
                    SettingValue::Plain(value) => plain_default(value, line)?,
                    _ => return problem(line, tr!("default needs a value")),
                });
            }
            "check" => match setting.value {
                SettingValue::Expression(expression) => column.checks.push(Check { name: None, expression }),
                _ => return problem(line, tr!("check needs an expression in backticks")),
            },
            "ref" => match setting.value {
                SettingValue::Relation(operator, other) => {
                    column.relations.push(InlineRelation { line, operator, other });
                }
                _ => return problem(line, tr!("ref needs a relation such as > users.id")),
            },
            _ => self.unknown_setting(&setting),
        }
        Ok(())
    }

    /// The type as text, and as a path when it could be the name of an enum.
    fn data_type(&mut self, column: &str) -> Read<(String, Option<Path>)> {
        let is_name = matches!(self.kind(), Kind::Word(_) | Kind::Quoted(_));
        if !is_name {
            return problem(self.line(), tr!("%{column} has no type", column));
        }
        let path = self.path(&tr!("a type"))?;
        let mut text = path.join(".");
        let mut is_plain = true;
        if self.is_sign('(') {
            let start = self.token().range.start;
            while !self.take_sign(')') {
                if matches!(self.kind(), Kind::NewLine | Kind::End) {
                    return problem(self.line(), tr!("The type of %{column} is not closed with )", column));
                }
                self.advance();
            }
            text.push_str(&self.source[start..self.previous_end()]);
            is_plain = false;
        }
        while self.is_sign('[') && matches!(self.following(), Kind::Sign(']') | Kind::Number(_)) {
            let start = self.token().range.start;
            self.advance();
            if let Kind::Number(_) = self.kind() {
                self.advance();
            }
            self.expect_sign(']', &tr!("after the size of the array"))?;
            text.push_str(&self.source[start..self.previous_end()]);
            is_plain = false;
        }
        let is_second_word = matches!(self.kind(), Kind::Word(word) if !word.eq_ignore_ascii_case("pk"));
        if is_second_word {
            let hint = format!("\"{text} {}\"", self.describe());
            return problem(self.line(), tr!("A type with spaces needs quotes, such as %{hint}", hint));
        }
        Ok((text, is_plain.then_some(path)))
    }

    fn checks(&mut self, table: &mut Table) -> Read<()> {
        let line = self.line();
        self.open_block(&tr!("after checks"))?;
        while self.has_entry(line)? {
            let Kind::Expression(expression) = self.kind() else {
                return self.unexpected(&tr!("an expression in backticks"));
            };
            let mut check = Check { name: None, expression: expression.clone() };
            self.advance();
            for setting in self.settings()? {
                match setting.key.as_str() {
                    "name" => check.name = Some(setting.text()?),
                    _ => self.unknown_setting(&setting),
                }
            }
            table.checks.push(check);
            self.end_of_line()?;
        }
        Ok(())
    }

    fn indexes(&mut self, table: &mut Table) -> Read<()> {
        let block_line = self.line();
        self.open_block(&tr!("after indexes"))?;
        while self.has_entry(block_line)? {
            let line = self.line();
            let mut index = Index { parts: self.index_parts()?, ..Index::default() };
            let mut is_primary_key = false;
            for setting in self.settings()? {
                match setting.key.as_str() {
                    "pk" | "primary key" => is_primary_key = true,
                    "unique" => index.is_unique = true,
                    "name" => index.name = Some(setting.text()?),
                    "type" => index.method = Some(setting.text()?.to_lowercase()),
                    "note" => index.note = Some(setting.text()?),
                    _ => self.unknown_setting(&setting),
                }
            }
            self.end_of_line()?;
            if !is_primary_key {
                table.indexes.push(index);
                continue;
            }
            if !table.primary_key.is_empty() {
                return problem(line, tr!("%{table} has two primary keys", table = table.name));
            }
            for part in index.parts {
                let IndexValue::Column(column) = part.value else {
                    return problem(line, tr!("A primary key is made of columns, not expressions"));
                };
                table.primary_key.push(column);
            }
        }
        Ok(())
    }

    fn index_parts(&mut self) -> Read<Vec<IndexPart>> {
        if !self.take_sign('(') {
            return Ok(vec![IndexPart { value: self.index_value()?, is_descending: false }]);
        }
        let mut parts = Vec::new();
        loop {
            self.skip_new_lines();
            let mut part = IndexPart { value: self.index_value()?, is_descending: false };
            for setting in self.settings()? {
                match setting.key.as_str() {
                    "desc" => part.is_descending = true,
                    "asc" => part.is_descending = false,
                    _ => self.unknown_setting(&setting),
                }
            }
            parts.push(part);
            self.skip_new_lines();
            if !self.take_sign(',') {
                break;
            }
        }
        self.expect_sign(')', &tr!("after the columns of the index"))?;
        Ok(parts)
    }

    fn index_value(&mut self) -> Read<IndexValue> {
        if let Kind::Expression(expression) = self.kind() {
            let expression = expression.clone();
            self.advance();
            return Ok(IndexValue::Expression(expression));
        }
        self.name(&tr!("a column or an expression in backticks")).map(IndexValue::Column)
    }

    // Relations

    fn reference(&mut self, line: usize) -> Read<()> {
        let is_named = matches!(self.kind(), Kind::Word(_) | Kind::Quoted(_));
        let name = if is_named { Some(self.path(&tr!("the name of the relation"))?.join(".")) } else { None };
        if self.take_sign(':') {
            self.skip_new_lines();
            return self.one_reference(name);
        }
        self.open_block(&tr!("or : after Ref"))?;
        while self.has_entry(line)? {
            self.one_reference(name.clone())?;
        }
        Ok(())
    }

    fn one_reference(&mut self, name: Option<String>) -> Read<()> {
        let line = self.line();
        let left = self.end()?;
        let operator = self.operator()?;
        let right = self.end()?;
        let mut relation_settings = RelationSettings { name, ..RelationSettings::default() };
        for setting in self.settings()? {
            let setting_line = setting.line;
            let action = |setting: Setting| {
                let words = setting.text()?;
                match Action::of_words(&words) {
                    Some(action) => Ok(Some(action)),
                    None => problem(setting_line, format!("{words} is not something a database does")),
                }
            };
            match setting.key.as_str() {
                "delete" => relation_settings.on_delete = action(setting)?,
                "update" => relation_settings.on_update = action(setting)?,
                "color" => relation_settings.color = Some(setting.text()?),
                "note" => relation_settings.note = Some(setting.text()?),
                "inactive" => relation_settings.is_inactive = true,
                _ => self.unknown_setting(&setting),
            }
        }
        self.written.relations.push(WrittenRelation {
            line,
            left,
            operator,
            right,
            is_inline: false,
            relation_settings,
        });
        self.end_of_line()
    }

    /// `schema.table.column` or `table.(first, second)`.
    fn end(&mut self) -> Read<WrittenEnd> {
        let line = self.line();
        let mut names = vec![self.name(&tr!("a table and a column, such as users.id"))?];
        while self.take_sign('.') {
            if self.take_sign('(') {
                let mut columns = vec![self.name(&tr!("a column"))?];
                while self.take_sign(',') {
                    columns.push(self.name(&tr!("a column"))?);
                }
                self.expect_sign(')', &tr!("after the columns"))?;
                return table_path(names, line).map(|table| WrittenEnd { table, columns });
            }
            names.push(self.name(&tr!("a column"))?);
        }
        let column = names.pop().unwrap_or_default();
        if names.is_empty() {
            return problem(line, tr!("%{column} names no column. Write it as %{column}.id", column));
        }
        table_path(names, line).map(|table| WrittenEnd { table, columns: vec![column] })
    }

    fn operator(&mut self) -> Read<Operator> {
        let is_left_optional = self.take_sign('?');
        let sign = if self.take_sign('<') {
            if self.take_sign('>') { OperatorSign::ManyToMany } else { OperatorSign::OneToMany }
        } else if self.take_sign('>') {
            OperatorSign::ManyToOne
        } else if self.take_sign('-') {
            OperatorSign::OneToOne
        } else {
            return self.unexpected(&tr!("one of > < - <>"));
        };
        Ok(Operator { sign, is_left_optional, is_right_optional: self.take_sign('?') })
    }

    // Settings

    /// What stands in square brackets here, or nothing.
    fn settings(&mut self) -> Read<Vec<Setting>> {
        let block_line = self.line();
        if !self.take_sign('[') {
            return Ok(Vec::new());
        }
        let mut settings = Vec::new();
        loop {
            self.skip_new_lines();
            if self.take_sign(']') {
                return Ok(settings);
            }
            let line = self.line();
            let key = self.plain_words();
            if key.is_empty() {
                if *self.kind() == Kind::End {
                    return problem(block_line, tr!("These settings are not closed with ]"));
                }
                return self.unexpected(&tr!("a setting"));
            }
            let key = key.to_lowercase();
            let value = if self.take_sign(':') { self.setting_value(&key)? } else { SettingValue::None };
            settings.push(Setting { line, key, value });
            self.skip_new_lines();
            if !self.take_sign(',') && !self.is_sign(']') {
                return self.unexpected(&tr!(", or ] after a setting"));
            }
        }
    }

    /// Words and dots without quotes, joined by the space or dot between them.
    fn plain_words(&mut self) -> String {
        let mut words = String::new();
        loop {
            match self.kind() {
                Kind::Word(word) | Kind::Quoted(word) => {
                    if !words.is_empty() && !words.ends_with('.') {
                        words.push(' ');
                    }
                    words.push_str(word);
                }
                Kind::Sign('.') if !words.is_empty() => words.push('.'),
                _ => return words,
            }
            self.advance();
        }
    }

    fn setting_value(&mut self, key: &str) -> Read<SettingValue> {
        self.skip_new_lines();
        if key == "ref" {
            let operator = self.operator()?;
            return Ok(SettingValue::Relation(operator, self.end()?));
        }
        let sign = if self.take_sign('-') {
            "-"
        } else {
            _ = self.take_sign('+');
            ""
        };
        let value = match self.kind() {
            Kind::Text(text) => SettingValue::Text(text.clone()),
            Kind::Expression(expression) => SettingValue::Expression(expression.clone()),
            Kind::Number(number) => SettingValue::Plain(format!("{sign}{number}")),
            Kind::Color(color) => SettingValue::Plain(color.clone()),
            Kind::Word(_) | Kind::Quoted(_) => return Ok(SettingValue::Plain(self.plain_words())),
            _ => return self.unexpected(&tr!("a value")),
        };
        self.advance();
        Ok(value)
    }

    fn unknown_setting(&mut self, setting: &Setting) {
        self.notice(setting.line, tr!("The setting %{key} is not used", key = setting.key));
    }
}

fn table_path(names: Vec<String>, line: usize) -> Read<Path> {
    if names.len() > 2 {
        return problem(line, tr!("A column is written as schema.table.column"));
    }
    Ok(names)
}

fn plain_default(value: String, line: usize) -> Read<DefaultValue> {
    let is_number = value.parse::<f64>().is_ok() && value.contains(|digit: char| digit.is_ascii_digit());
    let lower = value.to_lowercase();
    if is_number || matches!(lower.as_str(), "true" | "false" | "null") {
        return Ok(DefaultValue::Literal(lower));
    }
    // A value of an enum, written as status.active.
    match value.rsplit_once('.') {
        Some((_, value)) => Ok(DefaultValue::Text(value.to_owned())),
        None => problem(line, tr!("Put %{value} in quotes, or in backticks if it is an expression", value)),
    }
}

fn name_of(path: Path) -> Name {
    match path.as_slice() {
        [schema, name] => Name::new(schema, name),
        _ => Name::plain(&path.concat()),
    }
}

// From what is written to what it means

fn ways_to_write(name: &Name) -> Vec<Path> {
    match name.schema.as_str() {
        "" => vec![vec![name.name.clone()], vec!["public".to_owned(), name.name.clone()]],
        schema => vec![vec![schema.to_owned(), name.name.clone()]],
    }
}

fn resolve(written: Written) -> Read<Reading> {
    let mut design = written.design;
    let mut relations = written.relations;
    let enum_names = resolve_enums(&mut design, written.enums)?;
    let partials: HashMap<String, WrittenTable> =
        written.partials.into_iter().map(|partial| (partial.table.name.name.clone(), partial)).collect();

    let mut names: HashMap<Path, usize> = HashMap::new();
    let mut places = Vec::new();
    for written_table in written.tables {
        let line = written_table.line;
        let place = written_table.place.clone();
        let index = design.tables.len();
        let table = resolve_table(written_table, &partials, &enum_names, &mut relations)?;
        let name = &table.name;
        let mut known_as = ways_to_write(name);
        known_as.extend(table.alias.iter().map(|alias| vec![alias.clone()]));
        for path in known_as {
            if names.insert(path.clone(), index).is_some_and(|other| other != index) {
                return problem(line, tr!("There are two tables called %{path}", path = path.join(".")));
            }
        }
        design.tables.push(table);
        places.push(place);
    }

    let mut known_ends = HashSet::new();
    for relation in relations {
        let line = relation.line;
        let relation = resolve_relation(relation, &design, &names)?;
        let (from, to) = (&relation.from, &relation.to);
        let ends = (from.table.clone(), from.columns.clone(), to.table.clone(), to.columns.clone());
        if !known_ends.insert(ends) {
            let message =
                tr!("%{from} and %{to} already have this relation", from = from.table, to = to.table);
            return problem(line, message);
        }
        design.relations.push(relation);
    }
    for (mut group, members) in written.groups {
        for (path, line) in members {
            let Some(index) = names.get(&path) else {
                return problem(line, tr!("There is no table called %{path}", path = path.join(".")));
            };
            group.tables.push(design.tables[*index].name.clone());
        }
        design.groups.push(group);
    }
    Ok(Reading { design, places, notices: written.notices })
}

/// Every way to write the name of an enum, with its real name.
fn resolve_enums(design: &mut Design, enums: Vec<(Enum, Option<String>)>) -> Read<HashMap<Path, Name>> {
    let mut names = HashMap::new();
    for (item, alias) in enums {
        let name = item.name.clone();
        names.extend(ways_to_write(&name).into_iter().map(|path| (path, name.clone())));
        if let Some(alias) = alias {
            names.insert(vec![alias], name);
        }
        design.enums.push(item);
    }
    Ok(names)
}

fn resolve_table(
    written: WrittenTable,
    partials: &HashMap<String, WrittenTable>,
    enum_names: &HashMap<Path, Name>,
    relations: &mut Vec<WrittenRelation>,
) -> Read<Table> {
    let mut table = written.table;
    let mut columns: Vec<WrittenColumn> = Vec::new();
    // Names written in the table itself. These win over any partial, and a later partial over an earlier one.
    let mut own_names = HashSet::new();
    for part in written.body {
        match part {
            BodyPart::Column(column) => {
                if !own_names.insert(column.column.name.clone()) {
                    let message = tr!(
                        "%{table} has two columns called %{column}",
                        table = table.name,
                        column = column.column.name
                    );
                    return problem(column.line, message);
                }
                put_column(&mut columns, column);
            }
            BodyPart::Partial(name, line) => {
                let Some(partial) = partials.get(&name) else {
                    return problem(line, tr!("There is no partial called %{name}", name));
                };
                for part in &partial.body {
                    match part {
                        BodyPart::Column(column) if own_names.contains(&column.column.name) => {}
                        BodyPart::Column(column) => put_column(&mut columns, column.clone()),
                        BodyPart::Partial(_, line) => {
                            return problem(*line, tr!("A partial cannot use another partial"));
                        }
                    }
                }
                let used = &partial.table;
                table.color = table.color.or_else(|| used.color.clone());
                table.note = table.note.or_else(|| used.note.clone());
                table.indexes.extend(used.indexes.iter().cloned());
                table.checks.extend(used.checks.iter().cloned());
                if table.primary_key.is_empty() {
                    table.primary_key = used.primary_key.clone();
                }
            }
        }
    }

    let own_path = match table.name.schema.as_str() {
        "" => vec![table.name.name.clone()],
        schema => vec![schema.to_owned(), table.name.name.clone()],
    };
    let marked: Vec<_> = columns.iter().filter(|column| column.is_primary_key).collect();
    if !marked.is_empty() {
        table.primary_key = marked.iter().map(|column| column.column.name.clone()).collect();
    }
    let mut unique_columns = Vec::new();
    for written_column in columns {
        let mut column = written_column.column;
        if let Some(name) = written_column.type_path.and_then(|path| enum_names.get(&path)) {
            column.data_type = name.to_string();
        }
        if table.primary_key.contains(&column.name) {
            column.is_required = true;
        }
        if written_column.is_unique {
            unique_columns.push(Index::unique_column(&column.name));
        }
        table.checks.extend(written_column.checks);
        relations.extend(written_column.relations.into_iter().map(|relation| WrittenRelation {
            line: relation.line,
            left: WrittenEnd { table: own_path.clone(), columns: vec![column.name.clone()] },
            operator: relation.operator,
            right: relation.other,
            is_inline: true,
            relation_settings: RelationSettings::default(),
        }));
        table.columns.push(column);
    }
    table.indexes.splice(0..0, unique_columns);

    let indexed = table.indexes.iter().flat_map(|index| &index.parts).filter_map(|part| match &part.value {
        IndexValue::Column(column) => Some(column),
        IndexValue::Expression(_) => None,
    });
    if let Some(missing) = table.primary_key.iter().chain(indexed).find(|name| table.column(name).is_none()) {
        return problem(
            written.line,
            tr!("%{table} has an index on %{missing}, which it lacks", table = table.name, missing),
        );
    }
    Ok(table)
}

fn put_column(columns: &mut Vec<WrittenColumn>, column: WrittenColumn) {
    match columns.iter_mut().find(|known| known.column.name == column.column.name) {
        Some(known) => *known = column,
        None => columns.push(column),
    }
}

fn resolve_relation(
    written: WrittenRelation,
    design: &Design,
    names: &HashMap<Path, usize>,
) -> Read<Relation> {
    let line = written.line;
    let end = |end: WrittenEnd, is_optional: bool| {
        let Some(index) = names.get(&end.table) else {
            return problem(line, tr!("There is no table called %{table}", table = end.table.join(".")));
        };
        let table = &design.tables[*index];
        if let Some(missing) = end.columns.iter().find(|name| table.column(name).is_none()) {
            return problem(
                line,
                tr!("%{table} has no column called %{missing}", table = table.name, missing),
            );
        }
        Ok(End { table: table.name.clone(), columns: end.columns, is_optional })
    };
    let left = end(written.left, written.operator.is_left_optional)?;
    let right = end(written.right, written.operator.is_right_optional)?;
    if left.columns.len() != right.columns.len() {
        return problem(line, tr!("Both ends of a relation need the same number of columns"));
    }
    let (from, to, kind) = match written.operator.sign {
        OperatorSign::ManyToOne => (left, right, RelationKind::ManyToOne),
        OperatorSign::OneToMany => (right, left, RelationKind::ManyToOne),
        OperatorSign::OneToOne if written.is_inline => (left, right, RelationKind::OneToOne),
        OperatorSign::OneToOne => (right, left, RelationKind::OneToOne),
        OperatorSign::ManyToMany => (left, right, RelationKind::ManyToMany),
    };
    let settings = written.relation_settings;
    Ok(Relation {
        name: settings.name,
        from,
        to,
        kind,
        on_delete: settings.on_delete,
        on_update: settings.on_update,
        color: settings.color,
        note: settings.note,
        is_inactive: settings.is_inactive,
    })
}
