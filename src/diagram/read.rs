//! Reads the structure of a connected database, never its rows. A few questions for the whole database, however
//! many tables it has.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};

use super::{
    model::{
        Action, Check, Column, DefaultValue, Design, End, Enum, EnumValue, Index, IndexPart, IndexValue,
        Name, Relation, RelationKind, Table,
    },
    sql::Dialect,
};
use crate::{
    db::{Engine, Row, Server},
    schema::read_schema,
};

/// Lines of one answer. Enough for thousands of tables.
const MAX_LINES: usize = 100_000;

#[derive(Debug, Default)]
pub struct Database {
    pub design: Design,
    /// None when Swale cannot write tables for this engine.
    pub dialect: Option<Dialect>,
    /// What is there and not in the design.
    pub notices: Vec<String>,
}

pub async fn read_database(server: &Server) -> Result<Database> {
    let mut database = match server.engine() {
        Engine::Postgres => read_postgres(server).await?,
        Engine::MySql => read_mysql(server).await?,
        Engine::Sqlite => read_sqlite(server).await?,
        engine if engine.speaks_sql() => read_columns_only(server).await?,
        engine => bail!(said!("%{engine} has no tables to draw", engine = engine.label())),
    };
    mark_one_to_one(&mut database.design);
    Ok(database)
}

// Helpers

struct Lines {
    rows: Vec<Row>,
}

impl Lines {
    async fn of(server: &Server, query: &str) -> Result<Self> {
        let answer = server.run(query, MAX_LINES).await?;
        if answer.is_cut {
            bail!(said!(
                "This database has more than %{most} columns or indexes, which is too much to draw",
                most = MAX_LINES
            ));
        }
        Ok(Self { rows: answer.rows })
    }

    fn iter(&self) -> impl Iterator<Item = Line<'_>> {
        self.rows.iter().map(Line)
    }
}

struct Line<'a>(&'a Row);

impl Line<'_> {
    /// Empty for NULL.
    fn text(&self, position: usize) -> String {
        self.optional(position).unwrap_or_default()
    }

    fn optional(&self, position: usize) -> Option<String> {
        self.0.get(position).cloned().flatten()
    }

    fn note(&self, position: usize) -> Option<String> {
        self.optional(position).filter(|note| !note.trim().is_empty())
    }

    /// However the engine writes true.
    fn is(&self, position: usize) -> bool {
        matches!(self.text(position).as_str(), "t" | "true" | "1" | "YES")
    }
}

/// Tables by name, in the order of the names.
#[derive(Default)]
struct Tables(BTreeMap<Name, Table>);

impl Tables {
    fn add_column(&mut self, name: Name, column: Column) {
        let new = || Table { name: name.clone(), ..Table::default() };
        self.0.entry(name.clone()).or_insert_with(new).columns.push(column);
    }

    fn get(&mut self, name: &Name) -> Option<&mut Table> {
        self.0.get_mut(name)
    }

    /// Its columns are then required, whatever the server says about them.
    fn finish(self) -> Vec<Table> {
        let mut tables: Vec<_> = self.0.into_values().collect();
        for table in &mut tables {
            for column in &mut table.columns {
                column.is_required |= table.primary_key.contains(&column.name);
            }
        }
        tables
    }
}

/// Puts the columns of a relation together, which arrive as one line each.
#[derive(Default)]
struct Relations {
    relations: Vec<Relation>,
    positions: HashMap<(Name, String), usize>,
}

struct RelationLine {
    id: String,
    name: Option<String>,
    from: (Name, String),
    to: (Name, String),
    on_delete: Option<Action>,
    on_update: Option<Action>,
}

impl Relations {
    fn add(&mut self, line: RelationLine) {
        let ((from_table, from_column), (to_table, to_column)) = (line.from, line.to);
        let position = *self.positions.entry((from_table.clone(), line.id)).or_insert_with(|| {
            let end = |table| End { table, columns: Vec::new(), is_optional: false };
            self.relations.push(Relation {
                name: line.name,
                from: end(from_table),
                to: end(to_table),
                kind: RelationKind::ManyToOne,
                on_delete: line.on_delete,
                on_update: line.on_update,
                color: None,
                note: None,
                is_inactive: false,
            });
            self.relations.len() - 1
        });
        self.relations[position].from.columns.push(from_column);
        self.relations[position].to.columns.push(to_column);
    }

    /// Without those to a table that is not read, such as one in another database.
    fn finish(self, tables: &[Table], notices: &mut Vec<String>) -> Vec<Relation> {
        let is_read = |end: &End| tables.iter().any(|table| table.name == end.table);
        let (kept, dropped): (Vec<_>, Vec<_>) =
            self.relations.into_iter().partition(|relation| is_read(&relation.from) && is_read(&relation.to));
        let lost = dropped.iter().map(|relation| {
            tr!(
                "The relation from %{from} leads to %{to}, which is not drawn",
                from = relation.from.table,
                to = relation.to.table
            )
        });
        notices.extend(lost);
        kept
    }
}

/// What "no action" stands for is not worth a word.
fn action(words: &str) -> Option<Action> {
    Action::of_words(words).filter(|action| *action != Action::NoAction)
}

fn mark_one_to_one(design: &mut Design) {
    let Design { tables, relations, .. } = design;
    for relation in relations {
        let Some(table) = tables.iter().find(|table| table.name == relation.from.table) else { continue };
        let columns = &relation.from.columns;
        let covers = |index: &Index| {
            let names: Vec<_> = index
                .parts
                .iter()
                .filter_map(|part| match &part.value {
                    IndexValue::Column(name) => Some(name),
                    IndexValue::Expression(_) => None,
                })
                .collect();
            index.is_unique && names.len() == index.parts.len() && names == columns.iter().collect::<Vec<_>>()
        };
        if table.primary_key == *columns || table.indexes.iter().any(covers) {
            relation.kind = RelationKind::OneToOne;
        }
    }
}

/// A default as it stands in SQL. None for NULL.
pub(super) fn default_of_sql(text: &str) -> Option<DefaultValue> {
    let text = text.trim();
    let value = match text.rsplit_once("::") {
        Some((value, data_type)) if !data_type.contains(['\'', ')']) => value,
        _ => text,
    };
    if value.eq_ignore_ascii_case("null") {
        return None;
    }
    let inside = value.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\''));
    if let Some(inside) = inside
        && !inside.replace("''", "").contains('\'')
    {
        return Some(DefaultValue::Text(inside.replace("''", "'")));
    }
    let number = value.trim_start_matches('(').trim_end_matches(')');
    let is_literal = number.parse::<f64>().is_ok() || matches!(value, "true" | "false");
    if is_literal {
        return Some(DefaultValue::Literal(number.to_owned()));
    }
    Some(DefaultValue::Expression(text.to_owned()))
}

// PostgreSQL

const POSTGRES_TABLES: &str = "c.relkind in ('r', 'p') and c.relispartition is not true
    and n.nspname not in ('information_schema', 'crdb_internal') and n.nspname not like 'pg\\_%'";

async fn read_postgres(server: &Server) -> Result<Database> {
    let mut tables = Tables::default();
    let mut notices = Vec::new();
    let columns = Lines::of(
        server,
        &format!(
            "select n.nspname, c.relname, a.attname,
                case when t.typtype = 'e' and tn.nspname = 'public' then t.typname
                     when t.typtype = 'e' then tn.nspname || '.' || t.typname
                     else format_type(a.atttypid, a.atttypmod) end,
                a.attnotnull, a.attidentity <> '', a.attgenerated <> '',
                pg_get_expr(d.adbin, d.adrelid), col_description(c.oid, a.attnum),
                obj_description(c.oid, 'pg_class')
             from pg_attribute a
             join pg_class c on c.oid = a.attrelid
             join pg_namespace n on n.oid = c.relnamespace
             join pg_type t on t.oid = a.atttypid
             join pg_namespace tn on tn.oid = t.typnamespace
             left join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum
             where a.attnum > 0 and not a.attisdropped and {POSTGRES_TABLES}
             order by 1, 2, a.attnum"
        ),
    )
    .await?;
    for line in columns.iter() {
        let name = Name::new(&line.text(0), &line.text(1));
        let default = line.optional(7);
        let counts = line.is(5) || default.as_ref().is_some_and(|default| default.starts_with("nextval("));
        let is_generated = line.is(6);
        if is_generated {
            notices.push(tr!(
                "%{name}.%{text} is calculated by the server, which a design does not say",
                name,
                text = line.text(2)
            ));
        }
        let column = Column {
            name: line.text(2),
            data_type: line.text(3),
            is_required: line.is(4),
            increments: counts,
            default: default
                .filter(|_| !counts && !is_generated)
                .and_then(|default| default_of_sql(&default)),
            note: line.note(8),
        };
        tables.add_column(name.clone(), column);
        if let Some(table) = tables.get(&name) {
            table.note = line.note(9);
        }
    }

    let (constraints, checks, indexes, enums) = (
        Lines::of(
            server,
            &format!(
                "select n.nspname, c.relname, k.conname, k.contype = 'p', a.attname, fn.nspname, fc.relname,
                    fa.attname, k.confdeltype, k.confupdtype
                 from pg_constraint k
                 join pg_class c on c.oid = k.conrelid
                 join pg_namespace n on n.oid = c.relnamespace
                 cross join lateral generate_series(1, array_length(k.conkey, 1)) as place(at)
                 join pg_attribute a on a.attrelid = k.conrelid and a.attnum = k.conkey[place.at]
                 left join pg_class fc on fc.oid = k.confrelid
                 left join pg_namespace fn on fn.oid = fc.relnamespace
                 left join pg_attribute fa on fa.attrelid = k.confrelid and fa.attnum = k.confkey[place.at]
                 where k.contype in ('p', 'f') and k.conparentid = 0 and {POSTGRES_TABLES}
                 order by 1, 2, 3, place.at"
            ),
        )
        .await?,
        Lines::of(
            server,
            &format!(
                "select n.nspname, c.relname, k.conname, pg_get_expr(k.conbin, k.conrelid)
                 from pg_constraint k
                 join pg_class c on c.oid = k.conrelid
                 join pg_namespace n on n.oid = c.relnamespace
                 where k.contype = 'c' and {POSTGRES_TABLES} order by 1, 2, 3"
            ),
        )
        .await?,
        Lines::of(
            server,
            &format!(
                "select n.nspname, c.relname, ic.relname, i.indisunique, am.amname,
                    i.indpred is not null or i.indnatts > i.indnkeyatts or i.indisexclusion or exists (
                        select from pg_opclass o where o.oid = any(i.indclass::oid[]) and not o.opcdefault),
                    i.indkey[place.at - 1] = 0,
                    case when i.indkey[place.at - 1] = 0 then pg_get_indexdef(i.indexrelid, place.at, true)
                         else a.attname end,
                    i.indoption[place.at - 1] & 1
                 from pg_index i
                 join pg_class c on c.oid = i.indrelid
                 join pg_namespace n on n.oid = c.relnamespace
                 join pg_class ic on ic.oid = i.indexrelid
                 join pg_am am on am.oid = ic.relam
                 cross join lateral generate_series(1, i.indnkeyatts::int) as place(at)
                 left join pg_attribute a on a.attrelid = i.indrelid and a.attnum = i.indkey[place.at - 1]
                 where not i.indisprimary and {POSTGRES_TABLES}
                 order by 1, 2, 3, place.at"
            ),
        )
        .await?,
        Lines::of(
            server,
            "select n.nspname, t.typname, e.enumlabel
             from pg_enum e
             join pg_type t on t.oid = e.enumtypid
             join pg_namespace n on n.oid = t.typnamespace
             order by 1, 2, e.enumsortorder",
        )
        .await?,
    );

    let mut relations = Relations::default();
    for line in constraints.iter() {
        let name = Name::new(&line.text(0), &line.text(1));
        if !line.is(3) {
            let code = |position| match line.text(position).as_str() {
                "r" => Some(Action::Restrict),
                "c" => Some(Action::Cascade),
                "n" => Some(Action::SetNull),
                "d" => Some(Action::SetDefault),
                _ => None,
            };
            relations.add(RelationLine {
                id: line.text(2),
                name: line.optional(2),
                from: (name, line.text(4)),
                to: (Name::new(&line.text(5), &line.text(6)), line.text(7)),
                on_delete: code(8),
                on_update: code(9),
            });
        } else if let Some(table) = tables.get(&name) {
            table.primary_key.push(line.text(4));
            table.primary_key_name = line.optional(2);
        }
    }
    for line in checks.iter() {
        if let Some(table) = tables.get(&Name::new(&line.text(0), &line.text(1))) {
            table.checks.push(Check { name: line.optional(2), expression: line.text(3) });
        }
    }
    for line in indexes.iter() {
        let place = IndexPlace { table: Name::new(&line.text(0), &line.text(1)), name: line.text(2) };
        if line.is(5) {
            place.is_beyond_a_design(&mut notices);
            continue;
        }
        let value =
            if line.is(6) { IndexValue::Expression(line.text(7)) } else { IndexValue::Column(line.text(7)) };
        let method = Some(line.text(4)).filter(|method| method != "btree");
        place.add_part(&mut tables, line.is(3), method, IndexPart { value, is_descending: line.is(8) });
    }
    let mut design = Design { tables: tables.finish(), ..Design::default() };
    for line in enums.iter() {
        let name = Name::new(&line.text(0), &line.text(1));
        let value = EnumValue { name: line.text(2), note: None };
        match design.enums.last_mut() {
            Some(last) if last.name == name => last.values.push(value),
            _ => design.enums.push(Enum { name, values: vec![value] }),
        }
    }
    design.relations = relations.finish(&design.tables, &mut notices);
    design.database_type = Some(Dialect::Postgres.label().to_owned());
    Ok(Database { design, dialect: Some(Dialect::Postgres), notices })
}

struct IndexPlace {
    table: Name,
    name: String,
}

impl IndexPlace {
    fn is_beyond_a_design(&self, notices: &mut Vec<String>) {
        let Self { table, name } = self;
        let notice = tr!(
            "The index %{name} on %{table} has parts that a design cannot say. It stays as it is",
            name,
            table
        );
        if notices.last() != Some(&notice) {
            notices.push(notice);
        }
    }

    /// Parts of one index arrive together.
    fn add_part(self, tables: &mut Tables, is_unique: bool, method: Option<String>, part: IndexPart) {
        let Some(table) = tables.get(&self.table) else { return };
        match table.indexes.last_mut() {
            Some(last) if last.name.as_ref() == Some(&self.name) => last.parts.push(part),
            _ => table.indexes.push(Index {
                name: Some(self.name),
                parts: vec![part],
                is_unique,
                method,
                note: None,
            }),
        }
    }
}

// MySQL and MariaDB

async fn read_mysql(server: &Server) -> Result<Database> {
    let version = Lines::of(server, "select version()").await?;
    let is_mariadb = version.iter().any(|line| line.text(0).to_lowercase().contains("mariadb"));
    let dialect = if is_mariadb { Dialect::MariaDb } else { Dialect::MySql };
    let mut tables = Tables::default();
    let mut notices = Vec::new();

    let columns = Lines::of(
        server,
        "select c.table_name, c.column_name, c.column_type, c.is_nullable, c.column_default, c.extra,
            c.column_comment, t.table_comment, c.data_type,
            if(c.collation_name <> t.table_collation, c.collation_name, null)
         from information_schema.columns c
         join information_schema.tables t on t.table_schema = c.table_schema and t.table_name = c.table_name
         where c.table_schema = database() and t.table_type = 'BASE TABLE'
         order by c.table_name, c.ordinal_position",
    )
    .await?;
    for line in columns.iter() {
        let name = Name::plain(&line.text(0));
        let extra = line.text(5).to_lowercase();
        let place = format!("{name}.{}", line.text(1));
        let is_generated =
            extra.contains("virtual") || extra.contains("stored") || extra.contains("persistent");
        if is_generated {
            notices.push(tr!("%{place} is calculated by the server, which a design does not say", place));
        }
        let mut default = match line.optional(4) {
            _ if is_generated => None,
            None => None,
            Some(default) if is_mariadb => default_of_sql(&default),
            Some(default) if extra.contains("default_generated") => Some(DefaultValue::Expression(default)),
            // An old server says this without the word above.
            Some(default) if default.to_lowercase().starts_with("current_timestamp") => {
                Some(DefaultValue::Expression(default))
            }
            Some(default) if line.text(8) == "bit" => Some(DefaultValue::Expression(default)),
            Some(default) if default.parse::<f64>().is_ok() => Some(DefaultValue::Literal(default)),
            Some(default) => Some(DefaultValue::Text(default)),
        };
        if let Some(at) = extra.find("on update ") {
            match &mut default {
                Some(DefaultValue::Expression(expression)) => {
                    expression.push(' ');
                    expression.push_str(&extra[at..]);
                }
                _ => notices.push(tr!("%{place} is set on every update, which a design does not say", place)),
            }
        }
        let mut data_type = line.text(2);
        if let Some(collation) = line.optional(9) {
            data_type = format!("{data_type} collate {collation}");
        }
        let column = Column {
            name: line.text(1),
            data_type,
            is_required: !line.is(3),
            increments: extra.contains("auto_increment"),
            default,
            note: line.note(6),
        };
        tables.add_column(name.clone(), column);
        if let Some(table) = tables.get(&name) {
            table.note = line.note(7);
        }
    }

    let expression = if is_mariadb { "null" } else { "expression" };
    let indexes = Lines::of(
        server,
        &format!(
            "select table_name, index_name, non_unique, column_name, {expression}, sub_part, collation, index_type
             from information_schema.statistics where table_schema = database()
             order by table_name, index_name, seq_in_index"
        ),
    )
    .await?;
    for line in indexes.iter() {
        let place = IndexPlace { table: Name::plain(&line.text(0)), name: line.text(1) };
        let Some(table) = tables.get(&place.table) else { continue };
        if place.name == "PRIMARY" {
            table.primary_key.push(line.text(3));
            continue;
        }
        let column_type = table.column(&line.text(3)).map(|column| column.data_type.to_lowercase());
        let is_long = column_type.is_some_and(|name| name.contains("text") || name.contains("blob"));
        let is_cut = line.optional(5).is_some() && !is_long;
        if is_cut || !matches!(line.text(7).as_str(), "BTREE" | "HASH") {
            place.is_beyond_a_design(&mut notices);
            continue;
        }
        let value = match line.optional(3) {
            Some(column) => IndexValue::Column(column),
            None => IndexValue::Expression(line.text(4)),
        };
        let part = IndexPart { value, is_descending: line.text(6) == "D" };
        place.add_part(&mut tables, line.text(2) == "0", None, part);
    }

    let links = Lines::of(
        server,
        "select k.table_name, k.constraint_name, k.column_name, k.referenced_table_schema = database(),
            k.referenced_table_schema, k.referenced_table_name, k.referenced_column_name,
            r.delete_rule, r.update_rule
         from information_schema.key_column_usage k
         join information_schema.referential_constraints r
           on r.constraint_schema = k.constraint_schema and r.constraint_name = k.constraint_name
          and r.table_name = k.table_name
         where k.table_schema = database() and k.referenced_table_name is not null
         order by k.table_name, k.constraint_name, k.ordinal_position",
    )
    .await?;
    let mut relations = Relations::default();
    for line in links.iter() {
        let schema = if line.is(3) { String::new() } else { line.text(4) };
        relations.add(RelationLine {
            id: line.text(1),
            name: line.optional(1),
            from: (Name::plain(&line.text(0)), line.text(2)),
            to: (Name { schema, name: line.text(5) }, line.text(6)),
            on_delete: action(&line.text(7)),
            on_update: action(&line.text(8)),
        });
    }

    let owner = if is_mariadb { " and t.table_name = c.table_name" } else { "" };
    let checks = Lines::of(
        server,
        &format!(
            "select t.table_name, c.constraint_name, c.check_clause
             from information_schema.check_constraints c
             join information_schema.table_constraints t
               on t.constraint_schema = c.constraint_schema and t.constraint_name = c.constraint_name{owner}
             where t.table_schema = database() and t.constraint_type = 'CHECK' order by 1, 2"
        ),
    )
    .await;
    match checks {
        Ok(checks) => {
            for line in checks.iter() {
                // MariaDB adds this one to every JSON column.
                let is_wanted = !line.text(2).starts_with("json_valid(");
                if let Some(table) = tables.get(&Name::plain(&line.text(0))).filter(|_| is_wanted) {
                    // MySQL writes the quotes of a text with a backslash in front.
                    let expression = line.text(2).replace("\\'", "'");
                    table.checks.push(Check { name: line.optional(1), expression });
                }
            }
        }
        // MySQL before 8.0.16 has no checks and no table for them.
        Err(_) => notices.push(tr!("This server does not say which checks it has")),
    }

    let mut design = Design { tables: tables.finish(), ..Design::default() };
    design.relations = relations.finish(&design.tables, &mut notices);
    design.database_type = Some(dialect.label().to_owned());
    Ok(Database { design, dialect: Some(dialect), notices })
}

// SQLite

async fn read_sqlite(server: &Server) -> Result<Database> {
    let mut tables = Tables::default();
    let mut notices = vec![tr!("Checks in SQLite are not read")];
    // Attached files count as other schemas and are left out.
    let own_tables = "from pragma_table_list t";
    let is_own = "t.schema = 'main' and t.type = 'table' and t.name not like 'sqlite\\_%' escape '\\'";
    let columns = Lines::of(
        server,
        &format!(
            "select t.name, c.name, c.type, c.\"notnull\", c.dflt_value, c.pk, c.hidden > 1,
                s.sql like '%autoincrement%'
             {own_tables} join pragma_table_xinfo(t.name) c join sqlite_schema s on s.name = t.name
             where {is_own} and s.type = 'table' and c.hidden <> 1 order by t.name, c.cid"
        ),
    )
    .await?;
    let mut keys: BTreeMap<(Name, usize), String> = BTreeMap::new();
    for line in columns.iter() {
        let name = Name::plain(&line.text(0));
        let place_in_key: usize = line.text(5).parse()?;
        if place_in_key > 0 {
            keys.insert((name.clone(), place_in_key), line.text(1));
        }
        if line.is(6) {
            notices.push(tr!(
                "%{name}.%{text} is calculated, which a design does not say",
                name,
                text = line.text(1)
            ));
        }
        let column = Column {
            name: line.text(1),
            data_type: Some(line.text(2)).filter(|name| !name.is_empty()).unwrap_or_else(|| "any".into()),
            is_required: line.is(3),
            increments: place_in_key == 1 && line.is(7),
            default: line.optional(4).and_then(|default| default_of_sql(&default)),
            note: None,
        };
        tables.add_column(name, column);
    }
    for ((name, _), column) in keys {
        if let Some(table) = tables.get(&name) {
            table.primary_key.push(column);
        }
    }

    let indexes = Lines::of(
        server,
        &format!(
            "select t.name, i.name, i.\"unique\", i.origin = 'c', i.partial, c.cid = -2, c.name, c.\"desc\"
             {own_tables} join pragma_index_list(t.name) i join pragma_index_xinfo(i.name) c
             where {is_own} and i.origin <> 'pk' and c.key = 1 order by t.name, i.name, c.seqno"
        ),
    )
    .await?;
    let mut has_own_name = HashMap::new();
    for line in indexes.iter() {
        let place = IndexPlace { table: Name::plain(&line.text(0)), name: line.text(1) };
        if line.is(4) || line.is(5) {
            place.is_beyond_a_design(&mut notices);
            continue;
        }
        has_own_name.insert(place.name.clone(), line.is(3));
        let part = IndexPart { value: IndexValue::Column(line.text(6)), is_descending: line.is(7) };
        place.add_part(&mut tables, line.is(2), None, part);
    }
    // One that belongs to UNIQUE inside the table cannot be dropped by its name.
    for index in tables.0.values_mut().flat_map(|table| &mut table.indexes) {
        index.name = index.name.take().filter(|name| has_own_name[name]);
    }

    let links = Lines::of(
        server,
        &format!(
            "select t.name, f.id, f.\"from\", f.\"table\",
                coalesce(f.\"to\", (select k.name from pragma_table_info(f.\"table\") k where k.pk = f.seq + 1)),
                f.on_delete, f.on_update
             {own_tables} join pragma_foreign_key_list(t.name) f
             where {is_own} order by t.name, f.id, f.seq"
        ),
    )
    .await?;
    let mut relations = Relations::default();
    for line in links.iter() {
        relations.add(RelationLine {
            id: line.text(1),
            name: None,
            from: (Name::plain(&line.text(0)), line.text(2)),
            to: (Name::plain(&line.text(3)), line.text(4)),
            on_delete: action(&line.text(5)),
            on_update: action(&line.text(6)),
        });
    }
    let mut design = Design { tables: tables.finish(), ..Design::default() };
    design.relations = relations.finish(&design.tables, &mut notices);
    design.database_type = Some(Dialect::Sqlite.label().to_owned());
    Ok(Database { design, dialect: Some(Dialect::Sqlite), notices })
}

// The others

async fn read_columns_only(server: &Server) -> Result<Database> {
    let schema = read_schema(server).await?;
    let mut notices =
        vec![tr!("Keys and relations are not read from %{engine}", engine = server.engine().label())];
    if schema.is_cut {
        notices.push(tr!("There are more tables than are drawn"));
    }
    let tables = schema.tables.into_iter().map(|table| {
        let columns = table.columns.into_iter().map(|column| Column {
            name: column.name,
            data_type: column.data_type,
            ..Column::default()
        });
        Table { name: Name::new(&table.schema, &table.name), columns: columns.collect(), ..Table::default() }
    });
    let design = Design { tables: tables.collect(), ..Design::default() };
    Ok(Database { design, dialect: None, notices })
}

// As the start of a design

/// The structure as a person would write it, without the names that servers make up themselves.
pub fn as_new_design(database: &Database) -> Design {
    let mut design = database.design.clone();
    for relation in &mut design.relations {
        let start = format!("{}_", relation.from.table.name);
        let is_made_up = |name: &String| {
            let rest = name.strip_prefix(&start);
            rest.is_some_and(|rest| rest.ends_with("_fkey") || rest.starts_with("ibfk_"))
        };
        relation.name = relation.name.take().filter(|name| !is_made_up(name));
    }
    for table in &mut design.tables {
        table.primary_key_name = None;
        let start = format!("{}_", table.name.name);
        for index in &mut table.indexes {
            let is_made_up = |name: &String| {
                let is_postgres = name.starts_with(&start) && name.ends_with("_key") && index.is_unique;
                is_postgres || index.only_column() == Some(name)
            };
            let is_kept = index.name.as_ref().is_some_and(|name| !is_made_up(name));
            index.name = index.name.take().filter(|_| is_kept);
        }
        for check in &mut table.checks {
            let is_made_up = |name: &String| name.starts_with(&start) && name.contains("_check");
            check.name = check.name.take().filter(|name| !is_made_up(name));
        }
    }
    design
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_is_read_from_the_servers_sql() {
        let text = |text: &str| Some(DefaultValue::Text(text.into()));
        assert_eq!(default_of_sql("'O''Brien'::character varying"), text("O'Brien"));
        assert_eq!(default_of_sql("'a::b'::text"), text("a::b"));
        assert_eq!(default_of_sql("'-1'::integer"), text("-1"));
        assert_eq!(default_of_sql("NULL::character varying"), None);
        assert_eq!(default_of_sql("(-5)"), Some(DefaultValue::Literal("-5".into())));
        assert_eq!(default_of_sql("false"), Some(DefaultValue::Literal("false".into())));
        for expression in ["now()", "'a'::text || 'b'::text", "(now() - '1 day'::interval)"] {
            assert_eq!(default_of_sql(expression), Some(DefaultValue::Expression(expression.into())));
        }
    }
}
