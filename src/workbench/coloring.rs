//! What each word of a statement is, for its color.
//!
//! It reads words, not grammar. A grammar gives up on what it does not know and leaves the rest of the text white,
//! which happened with two statements after each other and with parts of a table's definition.
//!
//! shortcut: a column that is called like a keyword is only seen as a name after a dot or in quotes. A parser is the
//! next step if that is missed.

use std::{collections::HashSet, ops::Range, sync::LazyLock};

use super::lexer::{Part, part_at};
use crate::db::Engine;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Name,
    Keyword,
    Type,
    Function,
    Text,
    Number,
    Boolean,
    Comment,
    Operator,
}

impl Kind {
    /// As the theme calls it. None for the color of normal text.
    pub fn theme_name(self) -> Option<&'static str> {
        match self {
            Self::Name => None,
            Self::Keyword => Some("keyword"),
            Self::Type => Some("type"),
            Self::Function => Some("function"),
            Self::Text => Some("string"),
            Self::Number => Some("number"),
            Self::Boolean => Some("boolean"),
            Self::Comment => Some("comment"),
            Self::Operator => Some("operator"),
        }
    }
}

type Words = LazyLock<HashSet<&'static str>>;

static KEYWORDS: Words = LazyLock::new(|| {
    words(
        "\
    add after all alter always analyze and any as asc attach auto_increment autoincrement before begin between by \
    cascade case change check cluster collate column comment commit concurrently conflict constraint create cross \
    current_date current_time current_timestamp cycle database declare default deferrable deferred definer delete \
    desc describe detach distinct do drop each else elsif end engine enum except exclude execute exists explain \
    extension fetch filter final for foreign from full function generated glob grant group having identity if ilike \
    immediate immutable in include increment index inherits initially inner insert instead intersect into is join \
    language lateral left like limit loop materialized maxvalue merge minvalue modify natural no not \
    null nulls of offset on only or order outer over owned owner partition policy pragma prewhere primary \
    procedure raise range recursive references refresh regexp rename replace restrict return returning returns \
    revoke right rlike rollback row rows schema select sequence set settings show stable start strict table \
    tablespace temp temporary then to top trigger truncate union unique unlogged unsigned update using vacuum \
    values view virtual volatile when where window with without",
    )
});

/// Never a likely name of a column.
static TYPES: Words = LazyLock::new(|| {
    words(
        "\
    array bigint bigserial bit bool boolean bytea char character cidr datetime datetime2 decimal double float \
    float32 float64 inet int int16 int2 int32 int4 int64 int8 integer jsonb longtext lowcardinality macaddr \
    mediumint mediumtext money nullable numeric nvarchar real regclass serial smallint smallserial timestamptz \
    timetz tinyint tinytext tsquery tsvector uint16 uint32 uint64 uint8 uniqueidentifier uuid varbinary varchar \
    varying xml",
    )
});

/// Types that columns are named after too, so what stands before them decides.
static TYPES_OR_NAMES: Words =
    LazyLock::new(|| words("blob date interval json precision text time timestamp year zone"));

/// After these comes the name of something, even when a parenthesis follows it.
const BEFORE_A_NAME: [&str; 7] = ["constraint", "exists", "into", "references", "table", "update", "view"];

fn words(list: &'static str) -> HashSet<&'static str> {
    list.split_ascii_whitespace().collect()
}

/// The word or sign before the one that is looked at.
#[derive(Default)]
struct Before {
    word: String,
    kind: Option<Kind>,
    /// Goes on through the dots of `public.orders`.
    is_name_next: bool,
    /// Between `INDEX` and its `ON`, which is followed by a table there.
    is_index: bool,
}

/// Every part that is not space, in order.
pub fn kinds(text: &str, engine: Engine) -> Vec<(Range<usize>, Kind)> {
    let mut kinds = Vec::new();
    add_kinds(text, 0, engine, &mut kinds);
    kinds
}

fn add_kinds(text: &str, offset: usize, engine: Engine, kinds: &mut Vec<(Range<usize>, Kind)>) {
    let mut before = Before::default();
    let mut start = 0;
    while start < text.len() {
        let (part, range) = part_at(text, start, engine);
        start = range.end;
        let word = &text[range.clone()];
        let kind = match part {
            Part::Comment => Kind::Comment,
            Part::Code if word.trim().is_empty() => continue,
            Part::Quoted if word.starts_with('$') => {
                add_body(word, offset + range.start, engine, kinds);
                before = Before { kind: Some(Kind::Text), ..Before::default() };
                continue;
            }
            Part::Quoted if is_text(word, engine) => Kind::Text,
            Part::Quoted => Kind::Name,
            Part::Code => kind_of(&word.to_lowercase(), &before, &text[range.end..]),
        };
        kinds.push((offset + range.start..offset + range.end, kind));
        // A comment changes nothing about what comes after it.
        if kind != Kind::Comment {
            before = before.followed_by(word.to_lowercase(), kind);
        }
    }
}

/// `$tag$ .. $tag$`, where the text of a function stands. That is code too.
fn add_body(quoted: &str, offset: usize, engine: Engine, kinds: &mut Vec<(Range<usize>, Kind)>) {
    let tag = quoted[1..].find('$').map_or(quoted.len(), |end| end + 2);
    let body_end = quoted.len().saturating_sub(tag);
    if body_end < tag {
        kinds.push((offset..offset + quoted.len(), Kind::Text));
        return;
    }
    kinds.push((offset..offset + tag, Kind::Operator));
    add_kinds(&quoted[tag..body_end], offset + tag, engine, kinds);
    kinds.push((offset + body_end..offset + quoted.len(), Kind::Operator));
}

fn is_text(quoted: &str, engine: Engine) -> bool {
    quoted.starts_with('\'') || engine == Engine::MySql && quoted.starts_with('"')
}

fn kind_of(word: &str, before: &Before, after: &str) -> Kind {
    let after = after.trim_start();
    let Some(first) = word.chars().next() else { return Kind::Name };
    if first.is_ascii_digit() {
        return Kind::Number;
    }
    if !first.is_alphabetic() && first != '_' {
        return Kind::Operator;
    }
    let is_called = after.starts_with('(');
    if before.word == "." {
        return if is_called && !before.is_name_next { Kind::Function } else { Kind::Name };
    }
    // `'2'::integer`, with any type behind it.
    if before.word == "::" {
        return Kind::Type;
    }
    if after.starts_with('.') {
        return Kind::Name;
    }
    let is_keyword = match word {
        "true" | "false" => return Kind::Boolean,
        // Common names of columns, so only where they belong to another keyword.
        "key" => matches!(before.word.as_str(), "primary" | "foreign" | "duplicate" | "no"),
        "first" | "last" => matches!(before.word.as_str(), "nulls" | "fetch"),
        "action" => before.word == "no",
        "nothing" => before.word == "do",
        "replace" => !is_called,
        word => KEYWORDS.contains(word),
    };
    if is_keyword {
        Kind::Keyword
    } else if TYPES.contains(word) || TYPES_OR_NAMES.contains(word) && before.is_before_type(after) {
        Kind::Type
    } else if is_called && !before.is_name_next {
        Kind::Function
    } else {
        Kind::Name
    }
}

impl Before {
    fn is_before_type(&self, after: &str) -> bool {
        let is_word_before_type =
            matches!(self.word.as_str(), "as" | "type" | "returns" | "with" | "without" | "varying");
        // `date '2026-12-25'`
        is_word_before_type || after.starts_with('\'') || matches!(self.kind, Some(Kind::Name | Kind::Type))
    }

    fn followed_by(self, word: String, kind: Kind) -> Self {
        let is_keyword = kind == Kind::Keyword;
        let is_name_next = match kind {
            Kind::Keyword => {
                // `IF NOT EXISTS name`, but `WHERE EXISTS (..)` has no name to spoil.
                BEFORE_A_NAME.contains(&word.as_str()) || word == "on" && self.is_index
            }
            Kind::Name => self.is_name_next && word_goes_on(&self.word, self.kind),
            _ => word == "." && self.is_name_next,
        };
        let is_index = (is_keyword && word == "index") || (self.is_index && word != "on" && word != ";");
        // The lexer gives one sign at a time.
        let word = if word == ":" && self.word == ":" { "::".into() } else { word };
        Self { word, kind: Some(kind), is_name_next, is_index }
    }
}

/// Whether a dot may still follow the name: it stands right after the keyword or after another dot.
fn word_goes_on(before: &str, kind: Option<Kind>) -> bool {
    before == "." || kind == Some(Kind::Keyword)
}

#[cfg(test)]
mod tests {
    use super::{Kind, kinds};
    use crate::db::Engine;

    fn words_of(text: &str, wanted: Kind) -> Vec<&str> {
        let found = kinds(text, Engine::Postgres);
        found.into_iter().filter(|(_, kind)| *kind == wanted).map(|(range, _)| &text[range]).collect()
    }

    #[test]
    fn statements_after_each_other_look_the_same() {
        let update = r#"UPDATE "public"."orders" SET "status" = 'paid' WHERE "id" = '2'::integer"#;
        let both = format!("{update}\n{update}");
        let once = ["UPDATE", "SET", "WHERE"];
        assert_eq!(words_of(&both, Kind::Keyword), [once, once].concat());
        let names = [r#""public""#, r#""orders""#, r#""status""#, r#""id""#];
        assert_eq!(words_of(&both, Kind::Name), [names, names].concat());
        assert_eq!(words_of(&both, Kind::Text), ["'paid'", "'2'", "'paid'", "'2'"]);
        assert_eq!(words_of(&both, Kind::Type), ["integer", "integer"]);
    }

    #[test]
    fn a_definition_has_names_keywords_and_types() {
        let table = r#"CREATE TABLE "public"."orders" (
            "id" integer DEFAULT nextval('orders_id_seq'::regclass) NOT NULL,
            "placed_at" timestamp with time zone NOT NULL,
            CONSTRAINT "orders_pkey" PRIMARY KEY (id),
            CONSTRAINT "orders_customer_id_fkey" FOREIGN KEY (customer_id) REFERENCES customers(id) ON DELETE CASCADE
        );"#;
        let keywords = "CREATE TABLE DEFAULT NOT NULL with NOT NULL CONSTRAINT PRIMARY KEY CONSTRAINT FOREIGN KEY \
            REFERENCES ON DELETE CASCADE";
        assert_eq!(words_of(table, Kind::Keyword), keywords.split(' ').collect::<Vec<_>>());
        assert_eq!(words_of(table, Kind::Text), ["'orders_id_seq'"]);
        assert_eq!(words_of(table, Kind::Type), ["integer", "regclass", "timestamp", "time", "zone"]);
        assert_eq!(words_of(table, Kind::Function), ["nextval"]);
        assert!(words_of(table, Kind::Name).ends_with(&["customer_id", "customers", "id"]));
    }

    #[test]
    fn columns_named_after_types_and_keywords_stay_names() {
        let query =
            "SELECT date, key, o.order, lower(name) FROM public.orders o WHERE paid = true AND n > 1.5";
        assert_eq!(words_of(query, Kind::Keyword), ["SELECT", "FROM", "WHERE", "AND"]);
        assert_eq!(words_of(query, Kind::Function), ["lower"]);
        assert_eq!(words_of(query, Kind::Boolean), ["true"]);
        assert_eq!(words_of(query, Kind::Type), Vec::<&str>::new());
        assert_eq!(words_of("CREATE INDEX i ON t(lower(a))", Kind::Function), ["lower"]);
    }

    #[test]
    fn the_text_of_a_function_is_code() {
        let function = "CREATE FUNCTION f() RETURNS int AS $x$ SELECT 'a' $x$ LANGUAGE sql";
        assert_eq!(
            words_of(function, Kind::Keyword),
            ["CREATE", "FUNCTION", "RETURNS", "AS", "SELECT", "LANGUAGE"]
        );
        assert_eq!(words_of(function, Kind::Text), ["'a'"]);
    }
}
