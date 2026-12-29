//! Databases, schemas, views, sequences, routines and triggers: listing, creating, renaming, dropping, and the
//! text to edit them with.

use anyhow::{Context as _, Result, bail, ensure};

use super::{
    Effect, Step,
    names::{identifier, literal, qualified},
};
use crate::db::{Engine, Row, Server};

const MAX_OBJECTS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Database,
    Schema,
    Table,
    View,
    MaterializedView,
    Sequence,
    Function,
    Procedure,
    Trigger,
}

impl Kind {
    /// What can be made here by name. Tables have a form of their own.
    pub fn creatable(engine: Engine) -> &'static [Self] {
        match engine {
            Engine::Postgres => &[Self::Database, Self::Schema, Self::View, Self::Sequence],
            Engine::MySql => &[Self::Database, Self::View],
            _ => &[],
        }
    }

    /// Also what the servers are asked to answer, so it is translated where it is shown.
    pub fn label(self) -> &'static str {
        match self {
            Self::Database => phrase!("Database"),
            Self::Schema => phrase!("Schema"),
            Self::Table => phrase!("Table"),
            Self::View => phrase!("View"),
            Self::MaterializedView => phrase!("Materialized view"),
            Self::Sequence => phrase!("Sequence"),
            Self::Function => phrase!("Function"),
            Self::Procedure => phrase!("Procedure"),
            Self::Trigger => phrase!("Trigger"),
        }
    }

    /// Inside a sentence, in the language of the window.
    pub fn noun(self) -> String {
        tr!(match self {
            Self::Database => phrase!("database"),
            Self::Schema => phrase!("schema"),
            Self::Table => phrase!("table"),
            Self::View => phrase!("view"),
            Self::MaterializedView => phrase!("materialized view"),
            Self::Sequence => phrase!("sequence"),
            Self::Function => phrase!("function"),
            Self::Procedure => phrase!("procedure"),
            Self::Trigger => phrase!("trigger"),
        })
    }

    fn keyword(self) -> &'static str {
        match self {
            Self::Database => "DATABASE",
            Self::Schema => "SCHEMA",
            Self::Table => "TABLE",
            Self::View => "VIEW",
            Self::MaterializedView => "MATERIALIZED VIEW",
            Self::Sequence => "SEQUENCE",
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Trigger => "TRIGGER",
        }
    }

    pub fn has_definition(self) -> bool {
        matches!(self, Self::View | Self::Function | Self::Procedure | Self::Trigger)
    }

    fn of_label(label: &str) -> Result<Self> {
        const LISTED: [Kind; 8] = [
            Kind::Schema,
            Kind::Table,
            Kind::View,
            Kind::MaterializedView,
            Kind::Sequence,
            Kind::Function,
            Kind::Procedure,
            Kind::Trigger,
        ];
        LISTED
            .into_iter()
            .find(|kind| kind.label() == label)
            .with_context(|| said!("The server listed an unknown kind of object: %{label}", label))
    }
}

/// Something in the open database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    /// Empty for a database and a schema.
    pub schema: String,
    pub name: String,
    /// The types of the arguments of a PostgreSQL routine, because several can share a name. Empty otherwise.
    pub arguments: String,
    /// The table of a trigger. Empty otherwise.
    pub table: String,
}

impl Object {
    pub fn new(kind: Kind, schema: &str, name: &str) -> Self {
        Self {
            kind,
            schema: schema.to_owned(),
            name: name.to_owned(),
            arguments: String::new(),
            table: String::new(),
        }
    }

    /// Names it in a statement that drops or renames it.
    fn reference(&self, engine: Engine) -> String {
        let is_postgres = engine == Engine::Postgres;
        match self.kind {
            Kind::Function | Kind::Procedure if is_postgres => {
                format!("{}({})", qualified(engine, &self.schema, &self.name), self.arguments)
            }
            Kind::Trigger if is_postgres => {
                let table = qualified(engine, &self.schema, &self.table);
                format!("{} ON {table}", identifier(engine, &self.name))
            }
            _ => qualified(engine, &self.schema, &self.name),
        }
    }
}

/// Everything that can be renamed, dropped or edited, sorted by schema, kind and name.
pub async fn list(server: &Server) -> Result<Vec<Object>> {
    let query = match server.engine() {
        Engine::Postgres => {
            "WITH mine AS (
                 SELECT oid, nspname FROM pg_namespace
                 WHERE nspname <> 'information_schema' AND nspname !~ '^pg_'
             ), extension_members AS (
                 SELECT classid, objid FROM pg_depend WHERE deptype = 'e'
             )
             SELECT 'Schema', '', nspname, '', '' FROM mine
             UNION ALL
             SELECT CASE c.relkind WHEN 'v' THEN 'View' WHEN 'm' THEN 'Materialized view'
                                   WHEN 'S' THEN 'Sequence' ELSE 'Table' END,
                    mine.nspname, c.relname, '', ''
             FROM pg_class c JOIN mine ON mine.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'S')
               AND ('pg_class'::regclass, c.oid) NOT IN (SELECT classid, objid FROM extension_members)
             UNION ALL
             SELECT CASE p.prokind WHEN 'p' THEN 'Procedure' ELSE 'Function' END,
                    mine.nspname, p.proname, pg_get_function_identity_arguments(p.oid), ''
             FROM pg_proc p JOIN mine ON mine.oid = p.pronamespace
             WHERE p.prokind IN ('f', 'p', 'w')
               AND ('pg_proc'::regclass, p.oid) NOT IN (SELECT classid, objid FROM extension_members)
             UNION ALL
             SELECT 'Trigger', mine.nspname, t.tgname, '', c.relname
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN mine ON mine.oid = c.relnamespace
             WHERE NOT t.tgisinternal
             ORDER BY 2, 1, 3, 4, 5"
        }
        Engine::MySql => {
            "SELECT CASE WHEN TABLE_TYPE LIKE '%VIEW' THEN 'View' ELSE 'Table' END AS kind,
                    TABLE_SCHEMA AS place, TABLE_NAME AS name, '' AS arguments, '' AS on_table
             FROM information_schema.TABLES
             WHERE TABLE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
               AND TABLE_SCHEMA = COALESCE(DATABASE(), TABLE_SCHEMA)
             UNION ALL
             SELECT CASE ROUTINE_TYPE WHEN 'PROCEDURE' THEN 'Procedure' ELSE 'Function' END,
                    ROUTINE_SCHEMA, ROUTINE_NAME, '', ''
             FROM information_schema.ROUTINES
             WHERE ROUTINE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
               AND ROUTINE_SCHEMA = COALESCE(DATABASE(), ROUTINE_SCHEMA)
             UNION ALL
             SELECT 'Trigger', TRIGGER_SCHEMA, TRIGGER_NAME, '', EVENT_OBJECT_TABLE
             FROM information_schema.TRIGGERS
             WHERE TRIGGER_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
               AND TRIGGER_SCHEMA = COALESCE(DATABASE(), TRIGGER_SCHEMA)
             ORDER BY 2, 1, 3"
        }
        other => bail!(said!("Swale cannot administer %{other} yet", other = other.label())),
    };
    let result = server.run(query, MAX_OBJECTS).await?;
    result.rows.into_iter().map(read_object).collect()
}

fn read_object(row: Row) -> Result<Object> {
    let Ok([Some(kind), Some(schema), Some(name), Some(arguments), Some(table)]) = <[_; 5]>::try_from(row)
    else {
        bail!(said!("The server described an object in an unexpected way"));
    };
    Ok(Object { kind: Kind::of_label(&kind)?, schema, name, arguments, table })
}

/// `query` is the SELECT of a view, and ignored for everything else.
pub fn create(engine: Engine, object: &Object, query: &str) -> Result<Vec<Step>> {
    ensure!(!object.name.trim().is_empty(), said!("Give it a name"));
    let name = object.reference(engine);
    Ok(vec![match object.kind {
        Kind::Database => {
            let step = Step::quick(format!("CREATE DATABASE {name}"));
            if engine == Engine::Postgres { step.outside_transaction() } else { step }
        }
        Kind::Schema | Kind::Sequence if engine == Engine::Postgres => {
            Step::quick(format!("CREATE {} {name}", object.kind.keyword()))
        }
        Kind::View => {
            let query = query.trim().trim_end_matches(';');
            ensure!(!query.is_empty(), said!("Write the SELECT of the view"));
            Step::quick(format!("CREATE VIEW {name} AS\n{query}"))
        }
        kind => bail!(said!("A %{kind} cannot be created here", kind = kind.noun())),
    }])
}

pub fn rename(engine: Engine, object: &Object, new_name: &str) -> Result<Vec<Step>> {
    ensure!(!new_name.trim().is_empty(), said!("Give it a name"));
    ensure!(new_name != object.name, said!("This is the name it has"));
    let new = identifier(engine, new_name);
    let step = match (engine, object.kind) {
        (Engine::Postgres, kind) => {
            let step =
                Step::quick(format!("ALTER {} {} RENAME TO {new}", kind.keyword(), object.reference(engine)));
            if kind == Kind::Database { step.outside_transaction() } else { step }
        }
        (Engine::MySql, Kind::Table | Kind::View) => {
            let new = qualified(engine, &object.schema, new_name);
            Step::quick(format!("RENAME TABLE {} TO {new}", object.reference(engine)))
        }
        (engine, kind) => {
            bail!(said!("%{engine} cannot rename a %{kind}", engine = engine.label(), kind = kind.noun()))
        }
    };
    Ok(vec![step])
}

/// What happens to objects that use the dropped one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dependents {
    /// The server refuses while there are any, and names them.
    Refuse,
    DropToo,
}

pub fn drop(engine: Engine, object: &Object, dependents: Dependents) -> Vec<Step> {
    let mut statement = format!("DROP {} {}", object.kind.keyword(), object.reference(engine));
    if engine == Engine::Postgres && object.kind != Kind::Database {
        statement += match dependents {
            Dependents::Refuse => " RESTRICT",
            Dependents::DropToo => " CASCADE",
        };
    }
    let effect = if object.kind == Kind::Table { Effect::BlocksEverything } else { Effect::Quick };
    let step = Step::with_effect(statement, effect);
    let runs_alone = engine == Engine::Postgres && object.kind == Kind::Database;
    vec![if runs_alone { step.outside_transaction() } else { step }]
}

/// The statement that makes this object as it is now, for the editor.
pub async fn definition(server: &Server, object: &Object) -> Result<String> {
    let engine = server.engine();
    match engine {
        Engine::Postgres => postgres_definition(server, object).await,
        Engine::MySql => {
            let kind = object.kind.keyword();
            let shown = server.run(&format!("SHOW CREATE {kind} {}", object.reference(engine)), 1).await?;
            // The column has another place and name for every kind.
            let index = shown
                .columns
                .iter()
                .position(|column| {
                    column.name.starts_with("Create ") || column.name == "SQL Original Statement"
                })
                .context(said!("The server did not show the definition"))?;
            let row = shown.rows.into_iter().next().context(said!("It no longer exists"))?;
            let text = row.into_iter().nth(index).flatten().context(said!(
                "This user may not see the definition. It needs the right SHOW_ROUTINE or ownership"
            ))?;
            Ok(if object.kind == Kind::View {
                text.replacen("CREATE ", "CREATE OR REPLACE ", 1)
            } else {
                text
            })
        }
        other => bail!(said!("Swale cannot administer %{other} yet", other = other.label())),
    }
}

async fn postgres_definition(server: &Server, object: &Object) -> Result<String> {
    let schema = literal(Engine::Postgres, &object.schema);
    let name = literal(Engine::Postgres, &object.name);
    let query = match object.kind {
        // Replacing a view resets the options that are not written down.
        Kind::View => format!(
            "SELECT 'CREATE OR REPLACE VIEW ' || format('%I.%I', n.nspname, c.relname)
                    || coalesce(' WITH (' || array_to_string(c.reloptions, ', ') || ')', '')
                    || E' AS\n' || pg_get_viewdef(c.oid, true)
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = {schema} AND c.relname = {name} AND c.relkind = 'v'"
        ),
        Kind::Function | Kind::Procedure => format!(
            "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = {schema} AND p.proname = {name}
               AND pg_get_function_identity_arguments(p.oid) = {}",
            literal(Engine::Postgres, &object.arguments)
        ),
        Kind::Trigger => format!(
            "SELECT pg_get_triggerdef(t.oid, true) FROM pg_trigger t
             JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = {schema} AND c.relname = {} AND t.tgname = {name}",
            literal(Engine::Postgres, &object.table)
        ),
        kind => bail!(said!("A %{kind} has no text to edit", kind = kind.noun())),
    };
    let result = server.run(&query, 1).await?;
    let text = result.rows.into_iter().next().and_then(|row| row.into_iter().next()).flatten();
    text.context(said!("It no longer exists"))
}

/// Puts the edited text in the place of the object. The text has to make the same object again.
pub fn replace(engine: Engine, object: &Object, edited: &str) -> Result<Vec<Step>> {
    let edited = edited.trim();
    ensure!(!edited.is_empty(), said!("There is nothing to save"));
    let is_replacing = edited
        .split_whitespace()
        .take(3)
        .map(str::to_ascii_uppercase)
        .eq(["CREATE", "OR", "REPLACE"].map(str::to_owned));
    if is_replacing {
        return Ok(vec![Step::quick(edited)]);
    }
    ensure!(
        edited.split_whitespace().next().is_some_and(|word| word.eq_ignore_ascii_case("CREATE")),
        said!("The text has to start with CREATE")
    );
    // MySQL leaves the database out of the text it shows. Without one the CREATE would fail after the DROP.
    let place = (engine == Engine::MySql && !object.schema.is_empty())
        .then(|| Step::quick(format!("USE {}", identifier(engine, &object.schema))));
    let mut steps: Vec<Step> = place.into_iter().collect();
    steps.extend(drop(engine, object, Dependents::Refuse));
    steps.push(Step::quick(edited));
    Ok(steps)
}

/// PostgreSQL makes the new one in the same transaction. MySQL cannot, so a mistake in the new text would leave
/// nothing, and the old text has to be at hand.
pub fn loses_object_on_failure(engine: Engine, steps: &[Step]) -> bool {
    engine == Engine::MySql && steps.len() > 1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sequence {
    pub schema: String,
    pub name: String,
    /// None before it was used.
    pub last_value: Option<String>,
    pub increment: String,
    pub maximum: String,
}

/// Only PostgreSQL has them.
pub async fn sequences(server: &Server) -> Result<Vec<Sequence>> {
    let query = "SELECT schemaname, sequencename, increment_by, max_value, last_value
                 FROM pg_sequences ORDER BY 1, 2";
    let result = server.run(query, MAX_OBJECTS).await?;
    let sequences = result.rows.into_iter().map(|row| {
        let Ok([Some(schema), Some(name), Some(increment), Some(maximum), last_value]) =
            <[_; 5]>::try_from(row)
        else {
            bail!(said!("The server described a sequence in an unexpected way"));
        };
        Ok(Sequence { schema, name, last_value, increment, maximum })
    });
    sequences.collect()
}

pub fn restart_sequence(schema: &str, name: &str, next_value: i64) -> Vec<Step> {
    let name = qualified(Engine::Postgres, schema, name);
    vec![Step::quick(format!("ALTER SEQUENCE {name} RESTART WITH {next_value}"))]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(steps: Vec<Step>) -> String {
        steps[0].statement.clone()
    }

    #[test]
    fn names_each_kind_the_way_the_server_wants() {
        let mut function = Object::new(Kind::Function, "a", "f\"x");
        function.arguments = "integer, text".into();
        assert_eq!(
            first(drop(Engine::Postgres, &function, Dependents::Refuse)),
            r#"DROP FUNCTION "a"."f""x"(integer, text) RESTRICT"#
        );
        let mut trigger = Object::new(Kind::Trigger, "a", "t");
        trigger.table = "orders".into();
        assert_eq!(
            first(rename(Engine::Postgres, &trigger, "u").unwrap()),
            r#"ALTER TRIGGER "t" ON "a"."orders" RENAME TO "u""#
        );
        assert_eq!(first(drop(Engine::MySql, &trigger, Dependents::DropToo)), "DROP TRIGGER `a`.`t`");
        let view = Object::new(Kind::View, "a", "v");
        assert_eq!(first(rename(Engine::MySql, &view, "w").unwrap()), "RENAME TABLE `a`.`v` TO `a`.`w`");
        assert!(rename(Engine::MySql, &Object::new(Kind::Database, "", "d"), "e").is_err());
    }

    #[test]
    fn an_object_that_cannot_be_replaced_is_dropped_first() {
        let trigger = Object::new(Kind::Trigger, "a", "t");
        let steps = replace(Engine::MySql, &trigger, "CREATE TRIGGER t ...").unwrap();
        let statements: Vec<_> = steps.iter().map(|step| step.statement.as_str()).collect();
        assert_eq!(statements, ["USE `a`", "DROP TRIGGER `a`.`t`", "CREATE TRIGGER t ..."]);
        assert!(loses_object_on_failure(Engine::MySql, &steps));
        let view = Object::new(Kind::View, "a", "v");
        assert_eq!(
            replace(Engine::Postgres, &view, "create or\nreplace view v as select 1").unwrap().len(),
            1
        );
        assert!(replace(Engine::Postgres, &view, "DROP TABLE x").is_err());
    }
}
