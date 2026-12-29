//! PostgreSQL has no command that prints a table, so its statement is put together from the catalog.

use anyhow::{Context as _, Result};

use super::{
    ColumnDetails, Definition, IndexDetails, Object, ObjectCount, ObjectKind, Structure, read,
    read_definitions,
};
use crate::db::{
    Relation, RelationKind, Server,
    sql::{quote_identifier, quote_literal},
};

/// Every function, sequence and type that a person made: id, schema, kind, name. What belongs to an extension, to
/// an identity column or to a table is left out.
const OBJECTS: &str = "
    SELECT o.oid, n.nspname, o.kind, o.name
    FROM (
        SELECT 'pg_proc'::regclass AS catalog, oid, pronamespace AS namespace, 'function' AS kind,
               proname || '(' || pg_get_function_identity_arguments(oid) || ')' AS name
        FROM pg_proc WHERE prokind <> 'a'
        UNION ALL
        SELECT 'pg_class'::regclass, oid, relnamespace, 'sequence', relname
        FROM pg_class WHERE relkind = 'S'
        UNION ALL
        SELECT 'pg_type'::regclass, t.oid, t.typnamespace, 'type', t.typname
        FROM pg_type t LEFT JOIN pg_class c ON c.oid = t.typrelid
        WHERE t.typtype IN ('e', 'd', 'r') OR (t.typtype = 'c' AND c.relkind = 'c')
    ) AS o
    JOIN pg_namespace n ON n.oid = o.namespace
    WHERE n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
      AND NOT EXISTS (
          SELECT FROM pg_depend d
          WHERE d.classid = o.catalog AND d.objid = o.oid AND d.deptype IN ('e', 'i'))";

fn kind_name(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Function => "function",
        ObjectKind::Sequence => "sequence",
        ObjectKind::Type => "type",
    }
}

pub async fn count_objects(server: &Server) -> Result<Vec<ObjectCount>> {
    let query =
        format!("SELECT nspname, kind, count(*) FROM ({OBJECTS}) AS objects GROUP BY 1, 2 ORDER BY 1, 2");
    let rows = read(server, &query).await?;
    rows.into_iter()
        .map(|[schema, kind, count]| {
            let kind = match kind.as_str() {
                "function" => ObjectKind::Function,
                "sequence" => ObjectKind::Sequence,
                _ => ObjectKind::Type,
            };
            Ok(ObjectCount { schema, kind, count: count.parse()? })
        })
        .collect()
}

pub async fn list_objects(server: &Server, schema: &str, kind: ObjectKind) -> Result<Vec<Object>> {
    let query = format!(
        "SELECT oid, nspname, name FROM ({OBJECTS}) AS objects
         WHERE nspname = {} AND kind = {} ORDER BY name",
        quote_literal(schema),
        quote_literal(kind_name(kind))
    );
    let rows = read(server, &query).await?;
    Ok(rows.into_iter().map(|[id, schema, name]| Object { id, schema, name, kind }).collect())
}

pub async fn object_statement(server: &Server, object: &Object) -> Result<String> {
    let oid = quote_literal(&object.id);
    let query = match object.kind {
        ObjectKind::Function => format!("SELECT pg_get_functiondef({oid}::oid)"),
        ObjectKind::Sequence => format!(
            "SELECT format(E'CREATE SEQUENCE %I.%I AS %s\\n    INCREMENT BY %s\\n    MINVALUE %s MAXVALUE %s\\n    START WITH %s\\n    CACHE %s%s;',
                 n.nspname, c.relname, format_type(s.seqtypid, NULL), s.seqincrement, s.seqmin, s.seqmax,
                 s.seqstart, s.seqcache, CASE WHEN s.seqcycle THEN ' CYCLE' ELSE '' END)
             FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE s.seqrelid = {oid}::oid"
        ),
        ObjectKind::Type => format!(
            "SELECT CASE t.typtype
                 WHEN 'e' THEN format(E'CREATE TYPE %I.%I AS ENUM (\\n    %s\\n);', n.nspname, t.typname,
                     (SELECT string_agg(quote_literal(enumlabel), E',\\n    ' ORDER BY enumsortorder)
                      FROM pg_enum WHERE enumtypid = t.oid))
                 WHEN 'd' THEN format('CREATE DOMAIN %I.%I AS %s%s%s%s;', n.nspname, t.typname,
                     format_type(t.typbasetype, t.typtypmod),
                     E'\\n    DEFAULT ' || t.typdefault,
                     CASE WHEN t.typnotnull THEN E'\\n    NOT NULL' ELSE '' END,
                     (SELECT string_agg(format(E'\\n    CONSTRAINT %I %s', conname, pg_get_constraintdef(oid)), '' ORDER BY conname)
                      FROM pg_constraint WHERE contypid = t.oid AND contype = 'c'))
                 WHEN 'r' THEN format('CREATE TYPE %I.%I AS RANGE (SUBTYPE = %s);', n.nspname, t.typname,
                     (SELECT format_type(rngsubtype, NULL) FROM pg_range WHERE rngtypid = t.oid))
                 ELSE format(E'CREATE TYPE %I.%I AS (\\n    %s\\n);', n.nspname, t.typname,
                     (SELECT string_agg(format('%I %s', attname, format_type(atttypid, atttypmod)), E',\\n    ' ORDER BY attnum)
                      FROM pg_attribute WHERE attrelid = t.typrelid AND attnum > 0 AND NOT attisdropped))
             END
             FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE t.oid = {oid}::oid"
        ),
    };
    let [statement] = read(server, &query).await?.pop().context(said!("It no longer exists"))?;
    Ok(statement)
}

/// What only the statement needs.
struct Storage {
    /// Such as "UNLOGGED ". Empty for an ordinary table.
    persistence: String,
    /// What follows the list of columns, such as "PARTITION BY RANGE (day)".
    suffix: String,
    view_query: String,
    comment: String,
    has_row_security: bool,
}

pub async fn describe_relation(server: &Server, relation: &Relation) -> Result<Structure> {
    let oid = quote_literal(&relation.id);
    let storage = read_storage(server, &oid).await?;
    let columns = read_columns(server, &oid).await?;
    let indexes = read_indexes(server, &oid).await?;
    let constraints = read_definitions(
        server,
        &format!(
            "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint
             WHERE conrelid = {oid}::oid AND contype IN ('p', 'u', 'c', 'x')
             ORDER BY contype <> 'p', conname"
        ),
    )
    .await?;
    let references = read_definitions(
        server,
        &format!(
            "SELECT conname, pg_get_constraintdef(oid, true) FROM pg_constraint
             WHERE conrelid = {oid}::oid AND contype = 'f' ORDER BY conname"
        ),
    )
    .await?;
    // A partition repeats the keys of its parent.
    let referenced_by = read_definitions(
        server,
        &format!(
            "SELECT conrelid::regclass, pg_get_constraintdef(oid, true) FROM pg_constraint
             WHERE confrelid = {oid}::oid AND contype = 'f' AND conparentid = 0
             ORDER BY conrelid::regclass::text, conname"
        ),
    )
    .await?;
    let triggers = read_definitions(
        server,
        &format!(
            "SELECT tgname, pg_get_triggerdef(oid, true) FROM pg_trigger
             WHERE tgrelid = {oid}::oid AND NOT tgisinternal ORDER BY tgname"
        ),
    )
    .await?;
    let mut structure = Structure {
        columns: columns.iter().map(|column| column.details.clone()).collect(),
        indexes: indexes.iter().map(|index| index.details.clone()).collect(),
        constraints,
        references,
        referenced_by,
        triggers,
        ..Structure::default()
    };
    structure.statement = create_statement(relation, &storage, &columns, &indexes, &structure);
    Ok(structure)
}

async fn read_storage(server: &Server, oid: &str) -> Result<Storage> {
    let query = format!(
        "SELECT CASE c.relpersistence WHEN 'u' THEN 'UNLOGGED ' ELSE '' END,
                concat(
                    (SELECT E'\\nINHERITS (' || string_agg(inhparent::regclass::text, ', ' ORDER BY inhseqno) || ')'
                     FROM pg_inherits WHERE inhrelid = c.oid AND NOT c.relispartition),
                    E'\\nPARTITION BY ' || CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END,
                    (SELECT E'\\nSERVER ' || quote_ident(s.srvname) || coalesce(E'\\nOPTIONS (' ||
                         (SELECT string_agg(quote_ident(split_part(o, '=', 1)) || ' '
                                 || quote_literal(substr(o, strpos(o, '=') + 1)), ', ')
                          FROM unnest(f.ftoptions) o) || ')', '')
                     FROM pg_foreign_table f JOIN pg_foreign_server s ON s.oid = f.ftserver WHERE f.ftrelid = c.oid),
                    E'\\nWITH (' || array_to_string(c.reloptions, ', ') || ')'),
                CASE WHEN c.relkind IN ('v', 'm') THEN pg_get_viewdef(c.oid, true) END,
                obj_description(c.oid, 'pg_class'), c.relrowsecurity
         FROM pg_class c WHERE c.oid = {oid}::oid"
    );
    let [persistence, suffix, view_query, comment, has_row_security] =
        read(server, &query).await?.pop().context(said!("It no longer exists"))?;
    Ok(Storage { persistence, suffix, view_query, comment, has_row_security: has_row_security == "t" })
}

struct ColumnDefinition {
    details: ColumnDetails,
    /// Such as "DEFAULT now()" or "GENERATED ALWAYS AS IDENTITY". Empty without either.
    value_clause: String,
}

async fn read_columns(server: &Server, oid: &str) -> Result<Vec<ColumnDefinition>> {
    // The JSON way of reading attgenerated also works on servers from before it existed.
    let query = format!(
        "SELECT a.attname,
                format_type(a.atttypid, a.atttypmod) || coalesce(
                    (SELECT ' COLLATE ' || quote_ident(l.collname) FROM pg_collation l
                     WHERE l.oid = a.attcollation AND a.attcollation <> t.typcollation), ''),
                a.attnotnull,
                EXISTS (SELECT FROM pg_index i
                        WHERE i.indrelid = a.attrelid AND i.indisprimary AND a.attnum = ANY (i.indkey::int2[])),
                CASE
                    WHEN a.attidentity = 'a' THEN 'GENERATED ALWAYS AS IDENTITY'
                    WHEN a.attidentity = 'd' THEN 'GENERATED BY DEFAULT AS IDENTITY'
                    WHEN to_jsonb(a) ->> 'attgenerated' = 's'
                        THEN 'GENERATED ALWAYS AS (' || pg_get_expr(d.adbin, d.adrelid) || ') STORED'
                    WHEN to_jsonb(a) ->> 'attgenerated' = 'v'
                        THEN 'GENERATED ALWAYS AS (' || pg_get_expr(d.adbin, d.adrelid) || ') VIRTUAL'
                    ELSE 'DEFAULT ' || pg_get_expr(d.adbin, d.adrelid)
                END,
                col_description(a.attrelid, a.attnum)
         FROM pg_attribute a
         JOIN pg_type t ON t.oid = a.atttypid
         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
         WHERE a.attrelid = {oid}::oid AND a.attnum > 0 AND NOT a.attisdropped
         ORDER BY a.attnum"
    );
    let rows = read(server, &query).await?;
    let columns = rows.into_iter().map(|[name, data_type, is_required, is_in_key, value_clause, comment]| {
        let default = value_clause.strip_prefix("DEFAULT ").unwrap_or(&value_clause).to_owned();
        let details = ColumnDetails {
            name,
            data_type,
            is_nullable: is_required != "t",
            is_in_key: is_in_key == "t",
            default,
            comment,
        };
        ColumnDefinition { details, value_clause }
    });
    Ok(columns.collect())
}

struct IndexDefinition {
    details: IndexDetails,
    /// Made by a constraint, and so already part of the table's statement.
    belongs_to_constraint: bool,
}

async fn read_indexes(server: &Server, oid: &str) -> Result<Vec<IndexDefinition>> {
    let query = format!(
        "SELECT c.relname, pg_get_indexdef(i.indexrelid), pg_relation_size(i.indexrelid), s.idx_scan,
                EXISTS (SELECT FROM pg_constraint k
                        WHERE k.conindid = i.indexrelid AND k.conrelid = i.indrelid AND k.contype IN ('p', 'u', 'x'))
         FROM pg_index i
         JOIN pg_class c ON c.oid = i.indexrelid
         LEFT JOIN pg_stat_all_indexes s ON s.indexrelid = i.indexrelid
         WHERE i.indrelid = {oid}::oid
         ORDER BY NOT i.indisprimary, c.relname"
    );
    let rows = read(server, &query).await?;
    let indexes = rows.into_iter().map(|[name, definition, bytes, uses, belongs_to_constraint]| {
        let details = IndexDetails { name, definition, bytes: bytes.parse().ok(), uses: uses.parse().ok() };
        IndexDefinition { details, belongs_to_constraint: belongs_to_constraint == "t" }
    });
    Ok(indexes.collect())
}

fn create_statement(
    relation: &Relation,
    storage: &Storage,
    columns: &[ColumnDefinition],
    indexes: &[IndexDefinition],
    structure: &Structure,
) -> String {
    let name = format!("{}.{}", quote_identifier(&relation.schema), quote_identifier(&relation.name));
    let kind = match relation.kind {
        RelationKind::View => "VIEW",
        RelationKind::MaterializedView => "MATERIALIZED VIEW",
        RelationKind::ForeignTable => "FOREIGN TABLE",
        _ => "TABLE",
    };
    let mut statement = if storage.view_query.is_empty() {
        let lines: Vec<String> = columns
            .iter()
            .map(column_line)
            .chain(structure.constraints.iter().chain(&structure.references).map(constraint_line))
            .collect();
        format!(
            "CREATE {}{kind} {name} (\n    {}\n){};\n",
            storage.persistence,
            lines.join(",\n    "),
            storage.suffix
        )
    } else {
        let query = storage.view_query.trim_end().trim_end_matches(';');
        format!("CREATE {kind} {name}{} AS\n{query};\n", storage.suffix)
    };
    for index in indexes.iter().filter(|index| !index.belongs_to_constraint) {
        statement += &format!("\n{};\n", index.details.definition);
    }
    for trigger in &structure.triggers {
        statement += &format!("\n{};\n", trigger.text);
    }
    if storage.has_row_security {
        // Without this line a copy of the table would look complete and show every row to everyone.
        statement += &format!(
            "\nALTER TABLE {name} ENABLE ROW LEVEL SECURITY;\n-- The policies of this table are not listed here.\n"
        );
    }
    if !storage.comment.is_empty() {
        statement += &format!("\nCOMMENT ON {kind} {name} IS {};\n", quote_literal(&storage.comment));
    }
    for ColumnDefinition { details, .. } in columns.iter().filter(|column| !column.details.comment.is_empty())
    {
        let column = quote_identifier(&details.name);
        statement +=
            &format!("\nCOMMENT ON COLUMN {name}.{column} IS {};\n", quote_literal(&details.comment));
    }
    statement
}

fn column_line(column: &ColumnDefinition) -> String {
    let mut line = format!("{} {}", quote_identifier(&column.details.name), column.details.data_type);
    if !column.value_clause.is_empty() {
        line += &format!(" {}", column.value_clause);
    }
    if !column.details.is_nullable {
        line += " NOT NULL";
    }
    line
}

fn constraint_line(constraint: &Definition) -> String {
    format!("CONSTRAINT {} {}", quote_identifier(&constraint.name), constraint.text)
}
