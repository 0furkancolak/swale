//! What a statement can do. It lists what is known to be harmless, and everything else counts as destructive.

use bson::{Bson, Document};

use super::{
    Class,
    functions::{is_harmless, is_keyword},
    words::{Token, statements},
};
use crate::db::Engine;

pub fn classify(engine: Engine, text: &str) -> Class {
    match engine {
        Engine::Redis => classify_redis(text),
        Engine::Qdrant => classify_qdrant(text),
        Engine::MongoDb => classify_mongodb(text),
        Engine::Cassandra => classify_cql(text),
        Engine::Elasticsearch => classify_elasticsearch(text),
        Engine::Postgres | Engine::MySql | Engine::ClickHouse | Engine::Sqlite | Engine::SqlServer => {
            classify_sql(engine, text)
        }
    }
}

fn classify_sql(engine: Engine, text: &str) -> Class {
    let Some(statements) = statements(engine, text) else { return Class::Destroys };
    let classes = statements.iter().map(|statement| classify_statement(engine, statement));
    // An empty text or one of only comments does nothing, but nobody meant to send it.
    classes.max().unwrap_or(Class::Destroys)
}

/// Whether every statement in the text makes a new table, view, index or the like, so that nothing can be lost.
pub fn only_creates(engine: Engine, text: &str) -> bool {
    if !engine.speaks_sql() || classify_sql(engine, text) != Class::Changes {
        return false;
    }
    statements(engine, text).is_some_and(|statements| {
        statements.iter().all(|tokens| tokens.first().is_some_and(|first| first.is_word("CREATE")))
    })
}

fn classify_statement(engine: Engine, tokens: &[Token]) -> Class {
    if !has_balanced_parentheses(tokens) {
        return Class::Destroys;
    }
    if is_ending_a_session(engine, tokens) {
        return Class::Changes;
    }
    let first = tokens.iter().find(|token| !token.is('('));
    let Some(Token::Word(first)) = first else { return Class::Destroys };
    let class = match first.as_str() {
        "SELECT" | "WITH" | "VALUES" | "TABLE" if only_reads(engine, tokens) => Class::Reads,
        "SHOW" if engine != Engine::Postgres || is_plain_show(tokens) => {
            read_if(only_adds(engine, tokens, &["CREATE"]))
        }
        "PRAGMA" if engine == Engine::Sqlite && is_reading_pragma(tokens) => Class::Reads,
        "DESCRIBE" | "DESC" | "EXISTS" if matches!(engine, Engine::MySql | Engine::ClickHouse) => {
            read_if(only_reads(engine, tokens))
        }
        "EXPLAIN" => classify_explain(engine, tokens),
        "INSERT" if inserts_rows(engine, tokens) => Class::Changes,
        "UPDATE" if updates_pinned_rows(engine, tokens) => Class::Changes,
        "CREATE" if creates_something_new(engine, tokens) => Class::Changes,
        "ALTER" if only_adds_to_table(tokens) => Class::Changes,
        "COMMENT" if engine == Engine::Postgres && only_adds(engine, tokens, &[]) => Class::Changes,
        _ => Class::Destroys,
    };
    // Someone with a table named "select" quotes it, so a statement never starts with a parenthesis otherwise.
    if tokens[0].is('(') && class != Class::Reads { Class::Destroys } else { class }
}

fn read_if(only_reads: bool) -> Class {
    if only_reads { Class::Reads } else { Class::Destroys }
}

/// Words that write, or begin a statement that does, wherever they stand. A column with such a name has to be
/// quoted, or the statement is reviewed once more than needed.
const WRITING_WORDS: [&str; 34] = [
    "ALTER",
    "ATTACH",
    "BACKUP",
    "BULK",
    "CALL",
    "CREATE",
    "DBCC",
    "DELETE",
    "DENY",
    "DETACH",
    "DROP",
    "DUMPFILE",
    "EXEC",
    "EXECUTE",
    "GRANT",
    "INSERT",
    "INTO",
    "KILL",
    "LOAD",
    "MERGE",
    "OPTIMIZE",
    "OUTFILE",
    "OVERWRITE",
    "PRAGMA",
    "PREPARE",
    "READONLY",
    "RECONFIGURE",
    "REFRESH",
    "RESTORE",
    "REVOKE",
    "SHUTDOWN",
    "TRUNCATE",
    "UPDATE",
    "VACUUM",
];

/// SQL Server needs nothing between two statements, so these can begin another one anywhere. The last ones reach
/// other servers and files.
const SQL_SERVER_WRITING_WORDS: [&str; 24] = [
    "BEGIN",
    "CHECKPOINT",
    "COMMIT",
    "DECLARE",
    "DISABLE",
    "ENABLE",
    "GOTO",
    "IF",
    "LINENO",
    "RAISERROR",
    "RECEIVE",
    "ROLLBACK",
    "SAVE",
    "SEND",
    "SET",
    "SETUSER",
    "THROW",
    "UPDATETEXT",
    "USE",
    "WAITFOR",
    "WRITETEXT",
    "OPENDATASOURCE",
    "OPENQUERY",
    "OPENROWSET",
];

/// The pragmas that only tell something. With a value after "=" most of them would set it.
const READING_PRAGMAS: [&str; 13] = [
    "COLLATION_LIST",
    "COMPILE_OPTIONS",
    "DATABASE_LIST",
    "FOREIGN_KEY_CHECK",
    "FOREIGN_KEY_LIST",
    "INDEX_INFO",
    "INDEX_LIST",
    "INDEX_XINFO",
    "INTEGRITY_CHECK",
    "QUICK_CHECK",
    "TABLE_INFO",
    "TABLE_LIST",
    "TABLE_XINFO",
];

fn is_reading_pragma(tokens: &[Token]) -> bool {
    let is_listed =
        matches!(tokens.get(1), Some(Token::Word(name)) if READING_PRAGMAS.contains(&name.as_str()));
    is_listed && !tokens.iter().any(|token| token.is('='))
}

/// No writing word and no function that is not known to be harmless.
fn only_reads(engine: Engine, tokens: &[Token]) -> bool {
    only_adds(engine, tokens, &[]) && !has_pair(tokens, "NEXT", "VALUE")
}

/// Like `only_reads`, with some of the words allowed.
fn only_adds(engine: Engine, tokens: &[Token], allowed: &[&str]) -> bool {
    let has_no_writing_word = tokens.iter().enumerate().all(|(index, token)| {
        let Token::Word(word) = token else { return true };
        // `t.update` is a column, and `insert(` is checked as a function.
        let is_column = index > 0 && tokens[index - 1].is('.');
        let is_called = tokens.get(index + 1).is_some_and(|next| next.is('('));
        is_column
            || !(WRITING_WORDS.contains(&word.as_str())
                || (engine == Engine::SqlServer && SQL_SERVER_WRITING_WORDS.contains(&word.as_str())))
            || allowed.contains(&word.as_str())
            || (is_called && is_harmless(engine, word))
    });
    has_no_writing_word && calls_only_harmless_functions(engine, tokens)
}

fn calls_only_harmless_functions(engine: Engine, tokens: &[Token]) -> bool {
    let opens = (1..tokens.len()).filter(|index| tokens[*index].is('('));
    opens.into_iter().all(|open| is_harmless_call(engine, tokens, open))
}

/// Whether nothing unknown is called by the parenthesis at `open`.
fn is_harmless_call(engine: Engine, tokens: &[Token], open: usize) -> bool {
    let before = open.checked_sub(2).map(|index| &tokens[index]);
    let is_in_path = before.is_some_and(|token| token.is('.'));
    let (name, is_quoted) = match &tokens[open - 1] {
        Token::Word(name) => (name.clone(), false),
        // Capitals in a quoted name make it another function than the harmless one.
        Token::Name(name) if engine == Engine::Postgres && *name == name.to_lowercase() => {
            (name.to_uppercase(), true)
        }
        Token::Name(_) => (String::new(), true),
        // With another setting, MySQL reads a text in double quotes as a name.
        Token::Text => return false,
        Token::Number | Token::Symbol(_) => return true,
    };
    if is_in_path {
        // PostgreSQL's own functions may be named in full. Anything else in a path belongs to someone.
        let is_own = open >= 3
            && tokens[open - 3].is_word("PG_CATALOG")
            && !open.checked_sub(4).is_some_and(|index| tokens[index].is('.'));
        return engine == Engine::Postgres && is_own && is_harmless(engine, &name);
    }
    let word_before = match before {
        Some(Token::Word(word)) => Some(word.as_str()),
        _ => None,
    };
    is_harmless(engine, &name)
        || (!is_quoted && is_keyword(word_before, &name))
        // `CAST(x AS name(3))`, `WITH t AS name(...)` and `x::name(3)` name a type or are no SQL at all.
        || word_before == Some("AS")
        || (open >= 3 && tokens[open - 2].is(':') && tokens[open - 3].is(':'))
        || follows_a_table(engine, tokens, open - 1, &name)
        || is_common_table(tokens, open)
}

/// The name in `f(x) name(columns)` and in `sum(x) OVER (...)`. After `DISTINCT ON (x)` or `OPERATOR(x)` it would
/// be a call.
fn follows_a_table(engine: Engine, tokens: &[Token], name: usize, name_text: &str) -> bool {
    if name == 0 || !tokens[name - 1].is(')') {
        return false;
    }
    let mut depth = 0;
    let open = (0..name).rev().find(|index| {
        if tokens[*index].is(')') {
            depth += 1;
        } else if tokens[*index].is('(') {
            depth -= 1;
        }
        depth == 0
    });
    let Some(before) = open.and_then(|open| open.checked_sub(1)).map(|index| &tokens[index]) else {
        return false;
    };
    let Token::Word(before) = before else { return before.is(',') };
    let is_window = ["OVER", "FILTER"].contains(&name_text);
    let is_after_filter = is_window && ["FILTER", "GROUP"].contains(&before.as_str());
    is_after_filter || ["FROM", "JOIN", "LATERAL"].contains(&before.as_str()) || is_harmless(engine, before)
}

/// The name in `WITH name(columns) AS (SELECT`. A call can look like `f(x) AS (column type)`, so the query counts.
fn is_common_table(tokens: &[Token], open: usize) -> bool {
    if !has_word(tokens, "WITH") {
        return false;
    }
    let Some(close) = closing_parenthesis(tokens, open) else { return false };
    let mut rest = tokens[close + 1..].iter();
    if !rest.next().is_some_and(|token| token.is_word("AS")) {
        return false;
    }
    let mut rest = rest.skip_while(|token| token.is_word("NOT") || token.is_word("MATERIALIZED"));
    rest.next().is_some_and(|token| token.is('('))
        && rest.next().is_some_and(|token| {
            ["SELECT", "WITH", "VALUES", "INSERT", "UPDATE", "DELETE", "MERGE"]
                .iter()
                .any(|word| token.is_word(word))
        })
}

fn closing_parenthesis(tokens: &[Token], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.is('(') {
            depth += 1;
        } else if token.is(')') {
            depth -= 1;
            if depth == 0 {
                return Some(index);
            }
        }
    }
    None
}

fn has_balanced_parentheses(tokens: &[Token]) -> bool {
    let mut depth = 0_usize;
    for token in tokens {
        if token.is('(') {
            depth += 1;
        } else if token.is(')') {
            let Some(outer) = depth.checked_sub(1) else { return false };
            depth = outer;
        }
    }
    depth == 0
}

fn has_pair(tokens: &[Token], first: &str, second: &str) -> bool {
    tokens.windows(2).any(|pair| pair[0].is_word(first) && pair[1].is_word(second))
}

/// PostgreSQL shows one setting: `SHOW name`, `SHOW TIME ZONE`.
fn is_plain_show(tokens: &[Token]) -> bool {
    tokens.iter().all(|token| matches!(token, Token::Word(_) | Token::Name(_)) || token.is('.'))
}

/// Everything that may stand between EXPLAIN and the statement.
const EXPLAIN_OPTIONS: [&str; 45] = [
    "ACTIONS",
    "ANALYSE",
    "ANALYZE",
    "AST",
    "BUFFERS",
    "COMPACT",
    "COSTS",
    "DESCRIPTION",
    "DISTRIBUTED",
    "ESTIMATE",
    "EXPLAIN",
    "EXTENDED",
    "FALSE",
    "FORMAT",
    "GENERIC_PLAN",
    "GRAPH",
    "HEADER",
    "INDEXES",
    "JSON",
    "MEMORY",
    "NONE",
    "OFF",
    "ON",
    "ONELINE",
    "OPTIMIZE",
    "PARTITIONS",
    "PASSES",
    "PIPELINE",
    "PLAN",
    "PROJECTIONS",
    "QUERY",
    "SERIALIZE",
    "SETTINGS",
    "SORTING",
    "SUMMARY",
    "SYNTAX",
    "TEXT",
    "TIMING",
    "TRADITIONAL",
    "TREE",
    "TRUE",
    "VERBOSE",
    "WAL",
    "XML",
    "YAML",
];

/// With ANALYZE it runs what it explains, so it is as bad as that.
fn classify_explain(engine: Engine, tokens: &[Token]) -> Class {
    const EXPLAINED: [&str; 9] =
        ["SELECT", "WITH", "VALUES", "TABLE", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE"];
    let is_start = |token: &Token| EXPLAINED.iter().any(|word| token.is_word(word));
    let Some(mut start) = tokens.iter().position(is_start) else {
        // `EXPLAIN orders` in MySQL describes a table.
        let is_name = path_end(tokens, 1) == Some(tokens.len()) && !has_word(tokens, "ANALYZE");
        return read_if(engine == Engine::MySql && is_name);
    };
    while start > 1 && tokens[start - 1].is('(') {
        start -= 1;
    }
    let (options, explained) = tokens.split_at(start);
    let is_option = |token: &Token| match token {
        Token::Word(word) => EXPLAIN_OPTIONS.contains(&word.as_str()),
        Token::Number => true,
        Token::Symbol(symbol) => matches!(symbol, '(' | ')' | ',' | '='),
        Token::Name(_) | Token::Text => false,
    };
    if !options.iter().all(is_option) || !has_balanced_parentheses(options) {
        return Class::Destroys;
    }
    if has_word(options, "ANALYZE") || has_word(options, "ANALYSE") {
        return classify_statement(engine, explained);
    }
    // It is not run, but planning it already runs some functions.
    let called = after_insert_target(explained).unwrap_or(explained);
    read_if(has_balanced_parentheses(explained) && calls_only_harmless_functions(engine, called))
}

/// Where a name like `shop.orders` that begins at `start` ends.
fn path_end(tokens: &[Token], start: usize) -> Option<usize> {
    let is_name = |index: usize| matches!(tokens.get(index), Some(Token::Word(_) | Token::Name(_)));
    let mut end = start;
    loop {
        if !is_name(end) {
            return None;
        }
        end += 1;
        if !tokens.get(end).is_some_and(|token| token.is('.')) {
            return Some(end);
        }
        end += 1;
    }
}

/// What follows `INSERT INTO table`. In front of the columns the name of the table looks like a call.
fn after_insert_target(tokens: &[Token]) -> Option<&[Token]> {
    let into = tokens.iter().take(3).position(|token| token.is_word("INTO"))?;
    let is_plain = tokens[0].is_word("INSERT") && tokens[1..into].iter().all(|token| token.is_word("IGNORE"));
    // ClickHouse can also insert into a file or another server.
    let is_function = tokens[into..].iter().take(4).any(|token| token.is_word("FUNCTION"));
    let end = path_end(tokens, into + 1).filter(|_| is_plain && !is_function)?;
    Some(&tokens[end..])
}

fn inserts_rows(engine: Engine, tokens: &[Token]) -> bool {
    let Some(rest) = after_insert_target(tokens) else { return false };
    let updates_only_conflicts = rest.iter().enumerate().all(|(index, token)| {
        let before = index.checked_sub(1).map(|index| &rest[index]);
        !token.is_word("UPDATE") || before.is_some_and(|word| word.is_word("DO") || word.is_word("KEY"))
    });
    updates_only_conflicts && only_adds(engine, rest, &["UPDATE"])
}

fn has_word(tokens: &[Token], word: &str) -> bool {
    tokens.iter().any(|token| token.is_word(word))
}

/// `UPDATE t SET ... WHERE key = value AND ...`: every condition holds a column to one value, and none is always
/// true. Anything wider counts as destructive.
fn updates_pinned_rows(engine: Engine, tokens: &[Token]) -> bool {
    if !only_adds(engine, tokens, &["UPDATE"])
        || tokens.iter().filter(|token| token.is_word("UPDATE")).count() > 1
    {
        return false;
    }
    let Some(conditions) = after_top_level_where(tokens) else { return false };
    if ["FROM", "JOIN", "OR", "NOT", "LIMIT", "ORDER"].iter().any(|word| has_word(conditions, word))
        || has_word(tokens, "FROM")
        || has_word(tokens, "JOIN")
    {
        return false;
    }
    conditions.split(|token| token.is_word("AND")).all(pins_a_column)
}

/// The tokens after a WHERE that is not inside parentheses, without a RETURNING.
fn after_top_level_where(tokens: &[Token]) -> Option<&[Token]> {
    let mut depth = 0_usize;
    let mut start = None;
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Symbol('(') => depth += 1,
            Token::Symbol(')') => depth = depth.saturating_sub(1),
            _ if depth == 0 && token.is_word("WHERE") => start = Some(index + 1),
            _ if depth == 0 && token.is_word("RETURNING") && start.is_some() => {
                return Some(&tokens[start?..index]);
            }
            _ => {}
        }
    }
    start.map(|start| &tokens[start..])
}

/// `column = 'value'`, with a cast on the value if need be. `id = id` and `1 = 1` are always true.
fn pins_a_column(condition: &[Token]) -> bool {
    let Some(equals) = condition.iter().position(|token| token.is('=')) else { return false };
    let (column, value) = (&condition[..equals], &condition[equals + 1..]);
    let is_column = column.iter().enumerate().all(|(index, token)| match token {
        Token::Word(word) => index % 2 == 0 && !["TRUE", "FALSE", "NULL"].contains(&word.as_str()),
        Token::Name(_) => index % 2 == 0,
        _ => token.is('.') && index % 2 == 1,
    });
    let value = value.strip_prefix(&[Token::Symbol('-')]).unwrap_or(value);
    let (is_cast, value) = match value {
        [Token::Word(cast), Token::Symbol('('), inside @ .., Token::Symbol(')')] if cast == "CAST" => {
            (true, inside)
        }
        // The introducer of a MySQL string, such as x'00' or _utf8mb4'a'.
        [Token::Word(_), Token::Text] => (false, &value[1..]),
        _ => (false, value),
    };
    let is_type = |token: &Token| {
        matches!(token, Token::Word(_) | Token::Name(_) | Token::Number)
            || matches!(token, Token::Symbol('(' | ')' | ',' | '.' | '[' | ']'))
    };
    let is_value = match value {
        [Token::Text | Token::Number] => !is_cast,
        [Token::Text | Token::Number, Token::Symbol(':'), Token::Symbol(':'), cast @ ..] => {
            !is_cast && cast.iter().all(is_type)
        }
        [Token::Text | Token::Number, Token::Word(word), cast @ ..] => {
            is_cast && word == "AS" && cast.iter().all(is_type)
        }
        _ => false,
    };
    column.len() % 2 == 1 && is_column && is_value
}

/// Tables, views, indexes and schemas. What runs by itself later, such as a trigger or function, is not among them.
fn creates_something_new(engine: Engine, tokens: &[Token]) -> bool {
    const KINDS: [&str; 7] = ["TABLE", "VIEW", "INDEX", "SCHEMA", "DATABASE", "SEQUENCE", "TYPE"];
    const BEFORE_KIND: [&str; 9] = [
        "UNIQUE",
        "TEMP",
        "TEMPORARY",
        "UNLOGGED",
        "MATERIALIZED",
        "RECURSIVE",
        "FULLTEXT",
        "SPATIAL",
        "GLOBAL",
    ];
    let kind = tokens[1..].iter().find(|token| !BEFORE_KIND.iter().any(|word| token.is_word(word)));
    let is_known = kind.is_some_and(|kind| KINDS.iter().any(|word| kind.is_word(word)));
    let calls = without_definitions(tokens);
    is_known
        && !has_word(tokens, "REPLACE")
        && writes_only_in_actions(tokens)
        && (engine != Engine::ClickHouse || !has_word(tokens, "POPULATE"))
        && calls.is_none_or(|query| only_reads(engine, query))
}

/// The query of `CREATE ... AS SELECT`. The part before it has names and types in the place of functions.
fn without_definitions(tokens: &[Token]) -> Option<&[Token]> {
    let with = tokens.windows(2).position(|pair| pair[0].is_word("AS") && pair[1].is_word("WITH"));
    let start = with.or_else(|| tokens.iter().position(|token| token.is_word("SELECT")))?;
    Some(&tokens[start..])
}

/// DELETE and UPDATE only after ON, as in `ON DELETE CASCADE`, and no other writing word than the first.
fn writes_only_in_actions(tokens: &[Token]) -> bool {
    tokens.iter().enumerate().skip(1).all(|(index, token)| {
        let Token::Word(word) = token else { return true };
        let is_action = matches!(word.as_str(), "DELETE" | "UPDATE") && tokens[index - 1].is_word("ON");
        is_action || !WRITING_WORDS.contains(&word.as_str())
    })
}

/// `ALTER TABLE t ADD ..., ADD ...` and nothing else.
fn only_adds_to_table(tokens: &[Token]) -> bool {
    let is_table = tokens.get(1).is_some_and(|kind| kind.is_word("TABLE"));
    let is_before_name = |token: &&Token| ["IF", "EXISTS", "ONLY"].iter().any(|word| token.is_word(word));
    let name_start = 2 + tokens.iter().skip(2).take_while(is_before_name).count();
    let Some(name_end) = path_end(tokens, name_start).filter(|_| is_table) else { return false };
    let actions = &tokens[name_end..];
    let mut depth = 0_usize;
    let mut is_new_action = true;
    for token in actions {
        if is_new_action && !token.is_word("ADD") {
            return false;
        }
        match token {
            Token::Symbol('(') => depth += 1,
            Token::Symbol(')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        is_new_action = depth == 0 && token.is(',');
    }
    !actions.is_empty() && !is_new_action && writes_only_in_actions(tokens)
}

/// Exactly the statements that stop one session or its query, by number. They lose no data and no structure, except
/// for what that session had not committed.
fn is_ending_a_session(engine: Engine, tokens: &[Token]) -> bool {
    match (engine, tokens) {
        (Engine::Postgres, [select, Token::Word(function), open, Token::Number, close]) => {
            select.is_word("SELECT")
                && ["PG_TERMINATE_BACKEND", "PG_CANCEL_BACKEND"].contains(&function.as_str())
                && open.is('(')
                && close.is(')')
        }
        (Engine::MySql, [kill, Token::Number]) => kill.is_word("KILL"),
        (Engine::MySql, [kill, what, Token::Number]) => {
            kill.is_word("KILL") && (what.is_word("QUERY") || what.is_word("CONNECTION"))
        }
        (Engine::ClickHouse, [kill, query, condition, id, equals, Token::Text, mode @ ..]) => {
            kill.is_word("KILL")
                && query.is_word("QUERY")
                && condition.is_word("WHERE")
                && id.is_word("QUERY_ID")
                && equals.is('=')
                && matches!(mode, [] | [Token::Word(_)])
        }
        _ => false,
    }
}

/// Whether the text is one condition that can stand between parentheses after WHERE and only reads.
pub fn is_plain_condition(engine: Engine, filter: &str) -> bool {
    let Some(statements) = statements(engine, filter) else { return false };
    let [condition] = statements.as_slice() else { return false };
    // The line break is what the drivers put there too, and it ends a comment.
    let whole = format!("SELECT 1 WHERE ({filter}\n)");
    has_balanced_parentheses(condition) && classify_sql(engine, &whole) == Class::Reads
}

/// The statement that counts what a simple UPDATE or DELETE would hit, for the number in the review. None when it
/// is not simple enough to be sure of that.
pub fn count_statement(engine: Engine, text: &str) -> Option<String> {
    let all = statements(engine, text)?;
    let [tokens] = all.as_slice() else { return None };
    let words: Vec<&str> = text.split_whitespace().collect();
    let (name_start, next_word) = match tokens.as_slice() {
        [update, ..] if update.is_word("UPDATE") => (1, "SET"),
        [delete, from, ..] if delete.is_word("DELETE") && from.is_word("FROM") => (2, "WHERE"),
        _ => return None,
    };
    let name_end = path_end(tokens, name_start)?;
    let table = words.get(name_start)?.trim_end_matches(';');
    // Without this the word could be a comment or only a part of the name.
    if statements(engine, table)? != [tokens[name_start..name_end].to_vec()] {
        return None;
    }
    let is_whole_table = tokens.len() == name_end && next_word == "WHERE";
    let is_simple = tokens.get(name_end).is_some_and(|token| token.is_word(next_word))
        && !["FROM", "USING", "JOIN", "LIMIT", "ORDER", "CURRENT", "RETURNING"]
            .iter()
            .any(|word| has_word(&tokens[name_end..], word));
    if !is_whole_table && !is_simple {
        return None;
    }
    let capitals = text.to_ascii_uppercase();
    let count = match capitals.matches("WHERE").count() {
        0 => format!("SELECT count(*) FROM {table}"),
        1 if after_top_level_where(tokens).is_some() => {
            let condition = capitals.find("WHERE").map(|start| &text[start + "WHERE".len()..])?;
            let condition = condition.trim().trim_end_matches(';');
            if !is_plain_condition(engine, condition) {
                return None;
            }
            format!("SELECT count(*) FROM {table} WHERE ({condition}\n)")
        }
        // The word is also in a string, a name or a subquery.
        _ => return None,
    };
    (classify(engine, &count) == Class::Reads).then_some(count)
}

/// Commands that only read, out of those that Swale is used for. The driver also asks the server.
const REDIS_READS: [&str; 74] = [
    "BITCOUNT",
    "BITFIELD_RO",
    "BITPOS",
    "DBSIZE",
    "DUMP",
    "ECHO",
    "EXISTS",
    "EXPIRETIME",
    "GEODIST",
    "GEOHASH",
    "GEOPOS",
    "GEORADIUSBYMEMBER_RO",
    "GEORADIUS_RO",
    "GEOSEARCH",
    "GET",
    "GETBIT",
    "GETRANGE",
    "HEXISTS",
    "HEXPIRETIME",
    "HGET",
    "HGETALL",
    "HKEYS",
    "HLEN",
    "HMGET",
    "HPEXPIRETIME",
    "HPTTL",
    "HRANDFIELD",
    "HSCAN",
    "HSTRLEN",
    "HTTL",
    "HVALS",
    "INFO",
    "LCS",
    "LINDEX",
    "LLEN",
    "LOLWUT",
    "LPOS",
    "LRANGE",
    "MGET",
    "PEXPIRETIME",
    "PFCOUNT",
    "PING",
    "PTTL",
    "RANDOMKEY",
    "SCAN",
    "SCARD",
    "SDIFF",
    "SINTER",
    "SINTERCARD",
    "SISMEMBER",
    "SMEMBERS",
    "SMISMEMBER",
    "SORT_RO",
    "SRANDMEMBER",
    "SSCAN",
    "STRLEN",
    "SUBSTR",
    "SUNION",
    "TIME",
    "TTL",
    "TYPE",
    "XLEN",
    "XPENDING",
    "XRANGE",
    "XREAD",
    "XREVRANGE",
    "ZCARD",
    "ZCOUNT",
    "ZMSCORE",
    "ZRANGE",
    "ZRANK",
    "ZREVRANGE",
    "ZSCAN",
    "ZSCORE",
];

/// Whether a command reads can depend on its second word.
const REDIS_READING_PAIRS: [(&str, &str); 13] = [
    ("CLIENT", "ID"),
    ("CLIENT", "INFO"),
    ("CLIENT", "LIST"),
    ("COMMAND", "INFO"),
    ("CONFIG", "GET"),
    ("MEMORY", "STATS"),
    ("MEMORY", "USAGE"),
    ("OBJECT", "ENCODING"),
    ("OBJECT", "FREQ"),
    ("OBJECT", "IDLETIME"),
    ("OBJECT", "REFCOUNT"),
    ("SLOWLOG", "GET"),
    ("XINFO", "STREAM"),
];

/// Commands that write one key or a part of it.
const REDIS_CHANGES: [&str; 40] = [
    "APPEND",
    "DECR",
    "DECRBY",
    "EXPIRE",
    "EXPIREAT",
    "GEOADD",
    "HINCRBY",
    "HINCRBYFLOAT",
    "HMSET",
    "HSET",
    "HSETNX",
    "INCR",
    "INCRBY",
    "INCRBYFLOAT",
    "LINSERT",
    "LPUSH",
    "LPUSHX",
    "LSET",
    "MSET",
    "MSETNX",
    "PERSIST",
    "PEXPIRE",
    "PEXPIREAT",
    "PFADD",
    "PSETEX",
    "RPUSH",
    "RPUSHX",
    "SADD",
    "SET",
    "SETBIT",
    "SETEX",
    "SETNX",
    "SETRANGE",
    "XADD",
    "ZADD",
    "ZINCRBY",
    "COPY",
    "GETEX",
    "HEXPIRE",
    "HPERSIST",
];

fn classify_redis(text: &str) -> Class {
    // One command is one line. A second one would be an argument for the driver and a command for a reader.
    if text.trim().contains(['\n', '\r', '\0']) {
        return Class::Destroys;
    }
    let words: Vec<String> = text.split_whitespace().map(str::to_uppercase).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["CLIENT", "KILL", "ID", id] if id.bytes().all(|digit| digit.is_ascii_digit()) => Class::Changes,
        // A quoted or escaped name is not in these lists, so it counts as destructive.
        [command, ..] if REDIS_READS.contains(command) => Class::Reads,
        [command, second, ..] if REDIS_READING_PAIRS.contains(&(command, second)) => Class::Reads,
        // COPY can replace another key.
        ["COPY", .., "REPLACE"] => Class::Destroys,
        [command, ..] if REDIS_CHANGES.contains(command) => Class::Changes,
        _ => Class::Destroys,
    }
}

/// A command as the driver sends it: its first field is its name.
fn classify_mongodb(text: &str) -> Class {
    const READS: [&str; 11] = [
        "find",
        "aggregate",
        "count",
        "distinct",
        "listCollections",
        "listIndexes",
        "collStats",
        "dbStats",
        "serverStatus",
        "buildInfo",
        "ping",
    ];
    /// Stages that write, and operators that run a script on the server.
    const REFUSED: [&str; 5] = ["$out", "$merge", "$function", "$accumulator", "$where"];
    let Ok(command) = serde_json::from_str::<Document>(text) else { return Class::Destroys };
    let Some((name, value)) = command.iter().next() else { return Class::Destroys };
    if REFUSED.iter().any(|field| mentions(&command, field)) {
        return Class::Destroys;
    }
    match (name.as_str(), value) {
        ("explain", Bson::Document(explained)) => {
            let first = explained.keys().next();
            read_if(first.is_some_and(|name| READS.contains(&name.as_str())))
        }
        (name, _) if READS.contains(&name) => Class::Reads,
        ("insert" | "createIndexes", _) => Class::Changes,
        ("killOp", _)
            if command.get("op").is_some_and(|id| matches!(id, Bson::Int32(_) | Bson::Int64(_))) =>
        {
            Class::Changes
        }
        ("update", _) if updates_single_documents(&command) => Class::Changes,
        _ => Class::Destroys,
    }
}

/// Every update names one document by its id.
fn updates_single_documents(command: &Document) -> bool {
    let Ok(updates) = command.get_array("updates") else { return false };
    updates.iter().all(|update| {
        let Bson::Document(update) = update else { return false };
        let id = update.get_document("q").ok().and_then(|filter| filter.get("_id"));
        let is_one_value = match id {
            // `{"$ne": 0}` is a condition, and `{"$oid": "..."}` has already become an id.
            Some(Bson::Document(id)) => !id.keys().any(|key| key.starts_with('$')),
            Some(Bson::RegularExpression(_)) | None => false,
            Some(_) => true,
        };
        is_one_value && !matches!(update.get("multi"), Some(multi) if *multi != Bson::Boolean(false))
    })
}

fn mentions(document: &Document, wanted: &str) -> bool {
    fn is_in(value: &Bson, wanted: &str) -> bool {
        match value {
            Bson::Document(document) => mentions(document, wanted),
            Bson::Array(values) => values.iter().any(|value| is_in(value, wanted)),
            _ => false,
        }
    }
    document.iter().any(|(name, value)| name == wanted || is_in(value, wanted))
}

fn classify_qdrant(text: &str) -> Class {
    let mut words = text.split_whitespace();
    let method = words.next().unwrap_or_default().to_ascii_uppercase();
    let path = words.next().unwrap_or_default();
    // Dots and escapes can lead to another path than the one that is written here.
    if !path.starts_with('/') || path.contains(['%', '\\']) || path.contains("..") || path.contains("//") {
        return Class::Destroys;
    }
    let has_body = words.next().is_some();
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    const READING_CALLS: [&str; 5] = ["search", "query", "scroll", "count", "recommend"];
    match (method.as_str(), segments.as_slice()) {
        ("GET", _) if !has_body => Class::Reads,
        ("POST", ["collections", _, "points", call]) if READING_CALLS.contains(call) => Class::Reads,
        ("PUT", ["collections", _, "points"] | ["collections", _]) => Class::Changes,
        ("POST", ["collections", _, "points", "payload"]) => Class::Changes,
        ("PUT", ["collections", _, "points", "vectors"]) => Class::Changes,
        _ => Class::Destroys,
    }
}

/// The server takes one statement at a time, so its first words say what it does. Reading it whole like SQL would ask
/// for a review of every query that names a UUID.
fn classify_cql(text: &str) -> Class {
    let mut words = words_of_cql(text);
    let mut next = || words.next().unwrap_or_default();
    match (next().as_str(), next().as_str()) {
        ("SELECT" | "DESCRIBE" | "DESC" | "LIST", _) => Class::Reads,
        // Rows written with a time to live delete themselves later.
        ("INSERT" | "UPDATE", _) if text.to_uppercase().contains("TTL") => Class::Destroys,
        // An UPDATE without the whole key is refused by the server.
        ("INSERT", "INTO") | ("UPDATE", _) => Class::Changes,
        ("CREATE", second) if second != "OR" => Class::Changes,
        _ => Class::Destroys,
    }
}

/// In capitals and without comments. Ends at the first thing that is not a word.
pub(super) fn words_of_cql(text: &str) -> impl Iterator<Item = String> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            rest = rest.trim_start();
            rest = if rest.starts_with("--") || rest.starts_with("//") {
                rest.split_once('\n')?.1
            } else if let Some(comment) = rest.strip_prefix("/*") {
                comment.split_once("*/")?.1
            } else {
                break;
            };
        }
        let end = rest.find(|letter: char| !letter.is_ascii_alphabetic()).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        rest = after;
        (!word.is_empty()).then(|| word.to_uppercase())
    })
}

fn classify_elasticsearch(text: &str) -> Class {
    const READING_CALLS: [&str; 5] = ["_search", "_count", "_mget", "_field_caps", "_analyze"];
    /// The server takes these as GET too, although they make it work on its files.
    const WORKING_CALLS: [&str; 2] = ["_refresh", "_flush"];
    let mut words = text.split_whitespace();
    let method = words.next().unwrap_or_default().to_ascii_uppercase();
    let path = words.next().unwrap_or_default();
    // Dots and escapes can lead to another path than the one that is written here.
    if !path.starts_with('/') || path.contains(['%', '\\', '#']) || path.contains("..") || path.contains("//")
    {
        return Class::Destroys;
    }
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    // Without the check of the index, `_doc/_search` could be a document with the id "_search".
    let is_index = |name: &str| !name.is_empty() && !name.starts_with('_');
    match (method.as_str(), segments.as_slice()) {
        ("GET", parts) if !parts.iter().any(|part| WORKING_CALLS.contains(part)) => Class::Reads,
        ("POST", [call]) if READING_CALLS.contains(call) => Class::Reads,
        ("POST", [index, call]) if is_index(index) && READING_CALLS.contains(call) => Class::Reads,
        ("PUT", [index]) if is_index(index) => Class::Changes,
        ("POST", [index, "_doc"]) if is_index(index) => Class::Changes,
        ("PUT" | "POST", [index, "_doc" | "_create", _]) if is_index(index) => Class::Changes,
        ("POST", [index, "_update", _]) if is_index(index) => Class::Changes,
        _ => Class::Destroys,
    }
}

/// Whether this is one SELECT that surely only reads, for a program that asks for rows by itself. SHOW and the like
/// are refused, because they tell what other people do on the server.
pub fn is_one_query(engine: Engine, text: &str) -> bool {
    let starts_a_query = match statements(engine, text).as_deref() {
        Some([only]) => only.first().is_some_and(|first| first.is_word("SELECT") || first.is_word("WITH")),
        _ => false,
    };
    engine.speaks_sql() && starts_a_query && classify(engine, text) == Class::Reads
}

/// Whether a query names something of the server itself. Also when the text is not understood.
pub fn names_system_tables(engine: Engine, text: &str) -> bool {
    let Some(all) = statements(engine, text) else { return true };
    all.iter().flatten().any(|token| match token {
        Token::Word(name) | Token::Name(name) => is_system_name(engine, name),
        _ => false,
    })
}

/// Schemas, databases and tables where servers keep logins, settings and other people's statements.
pub fn is_system_name(engine: Engine, name: &str) -> bool {
    let name = name.to_lowercase();
    match engine {
        Engine::Postgres => name.starts_with("pg_") || name == "crdb_internal",
        Engine::MySql => {
            ["mysql", "sys", "performance_schema", "processlist", "user_attributes"].contains(&name.as_str())
        }
        Engine::ClickHouse => name == "system",
        Engine::SqlServer => ["sys", "master", "msdb"].contains(&name.as_str()),
        Engine::MongoDb => {
            ["admin", "local", "config"].contains(&name.as_str()) || name.starts_with("system.")
        }
        Engine::Cassandra => name == "system" || name.starts_with("system_"),
        Engine::Elasticsearch => name.starts_with('.'),
        Engine::Sqlite | Engine::Redis | Engine::Qdrant => false,
    }
}
