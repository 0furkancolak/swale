//! Users, roles and what they may do.

use anyhow::{Result, bail, ensure};

use super::{
    Step,
    names::{identifier, literal, qualified},
    password::{self, Storage},
};
use crate::{
    db::{Engine, QueryResult, Server},
    transfer::tools::version,
};

const MAX_ROWS: usize = 10_000;

/// Someone who can log in, or a group of rights. PostgreSQL makes no difference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Role {
    pub name: String,
    /// Where a MySQL user may connect from. Empty on PostgreSQL.
    pub host: String,
    pub can_login: bool,
    /// May do everything, whatever the rights say.
    pub is_administrator: bool,
    /// Whose rights it also has, separated by commas.
    pub member_of: String,
}

impl Role {
    pub fn new(name: &str, host: &str) -> Self {
        Self {
            name: name.to_owned(),
            host: host.to_owned(),
            can_login: true,
            is_administrator: false,
            member_of: String::new(),
        }
    }

    /// The way a statement names it.
    fn reference(&self, engine: Engine) -> String {
        match engine {
            Engine::MySql => format!("{}@{}", literal(engine, &self.name), literal(engine, &self.host)),
            _ => identifier(engine, &self.name),
        }
    }

    pub fn label(&self) -> String {
        if self.host.is_empty() { self.name.clone() } else { format!("{}@{}", self.name, self.host) }
    }
}

pub async fn roles(server: &Server) -> Result<Vec<Role>> {
    let (_, is_mariadb) = version(server).await?;
    let query = match server.engine() {
        Engine::Postgres => {
            "SELECT r.rolname, '', r.rolcanlogin::int, r.rolsuper::int,
                    coalesce(string_agg(g.rolname, ', ' ORDER BY g.rolname), '')
             FROM pg_roles r
             LEFT JOIN pg_auth_members m ON m.member = r.oid LEFT JOIN pg_roles g ON g.oid = m.roleid
             WHERE r.rolname !~ '^pg_'
             GROUP BY r.rolname, r.rolcanlogin, r.rolsuper ORDER BY 1"
        }
        Engine::MySql if is_mariadb => {
            "SELECT User, Host, is_role = 'N', Super_priv = 'Y', '' FROM mysql.user ORDER BY User, Host"
        }
        Engine::MySql => {
            "SELECT u.User, u.Host, u.account_locked = 'N', u.Super_priv = 'Y',
                    COALESCE(GROUP_CONCAT(e.FROM_USER ORDER BY e.FROM_USER SEPARATOR ', '), '')
             FROM mysql.user u LEFT JOIN mysql.role_edges e ON e.TO_USER = u.User AND e.TO_HOST = u.Host
             WHERE u.User NOT LIKE 'mysql.%'
             GROUP BY u.User, u.Host, u.account_locked, u.Super_priv ORDER BY u.User, u.Host"
        }
        other => bail!(said!("Swale cannot manage the users of %{other} yet", other = other.label())),
    };
    let result = server.run(query, MAX_ROWS).await?;
    let roles = result.rows.into_iter().map(|row| {
        let Ok([Some(name), Some(host), can_login, is_administrator, member_of]) = <[_; 5]>::try_from(row)
        else {
            bail!(said!("The server described a user in an unexpected way"));
        };
        let is_true = |value: Option<String>| value.as_deref() == Some("1");
        Ok(Role {
            name,
            host,
            can_login: is_true(can_login),
            is_administrator: is_true(is_administrator),
            member_of: member_of.unwrap_or_default(),
        })
    });
    roles.collect()
}

/// Who may do what on which object: user, kind, object, rights, and which of them it may pass on.
pub async fn rights(server: &Server) -> Result<QueryResult> {
    let query = match server.engine() {
        Engine::Postgres => {
            r#"WITH given AS (
                   SELECT CASE c.relkind WHEN 'S' THEN 'Sequence' WHEN 'v' THEN 'View' WHEN 'm' THEN 'Materialized view'
                                         ELSE 'Table' END AS kind,
                          n.nspname || '.' || c.relname AS object, a.*
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                   CROSS JOIN LATERAL aclexplode(coalesce(c.relacl,
                       acldefault((CASE c.relkind WHEN 'S' THEN 's' ELSE 'r' END)::"char", c.relowner))) a
                   WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S')
                     AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
                   UNION ALL
                   SELECT 'Schema', n.nspname, a.* FROM pg_namespace n
                   CROSS JOIN LATERAL aclexplode(coalesce(n.nspacl, acldefault('n', n.nspowner))) a
                   WHERE n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
                   UNION ALL
                   SELECT 'Database', d.datname, a.* FROM pg_database d
                   CROSS JOIN LATERAL aclexplode(coalesce(d.datacl, acldefault('d', d.datdba))) a
                   WHERE d.datname = current_database()
                   UNION ALL
                   SELECT 'Function', n.nspname || '.' || p.proname, a.* FROM pg_proc p
                   JOIN pg_namespace n ON n.oid = p.pronamespace
                   CROSS JOIN LATERAL aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
                   WHERE n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
               )
               SELECT coalesce(r.rolname, 'PUBLIC') AS "user", kind, object,
                      string_agg(DISTINCT privilege_type, ', ') AS "rights",
                      coalesce(string_agg(DISTINCT privilege_type, ', ') FILTER (WHERE is_grantable), '')
                          AS "may_pass_on"
               FROM given LEFT JOIN pg_roles r ON r.oid = given.grantee
               GROUP BY 1, 2, 3 ORDER BY 1, 2, 3"#
        }
        Engine::MySql => {
            "SELECT GRANTEE AS `user`, 'Server' AS `kind`, '*' AS `object`,
                    GROUP_CONCAT(PRIVILEGE_TYPE ORDER BY PRIVILEGE_TYPE SEPARATOR ', ') AS `rights`,
                    MAX(IS_GRANTABLE) AS `may_pass_on`
             FROM information_schema.USER_PRIVILEGES GROUP BY GRANTEE
             UNION ALL
             SELECT GRANTEE, 'Database', TABLE_SCHEMA,
                    GROUP_CONCAT(PRIVILEGE_TYPE ORDER BY PRIVILEGE_TYPE SEPARATOR ', '), MAX(IS_GRANTABLE)
             FROM information_schema.SCHEMA_PRIVILEGES GROUP BY GRANTEE, TABLE_SCHEMA
             UNION ALL
             SELECT GRANTEE, 'Table', CONCAT(TABLE_SCHEMA, '.', TABLE_NAME),
                    GROUP_CONCAT(PRIVILEGE_TYPE ORDER BY PRIVILEGE_TYPE SEPARATOR ', '), MAX(IS_GRANTABLE)
             FROM information_schema.TABLE_PRIVILEGES GROUP BY GRANTEE, TABLE_SCHEMA, TABLE_NAME
             ORDER BY 1, 2, 3"
        }
        other => bail!(said!("Swale cannot manage the users of %{other} yet", other = other.label())),
    };
    server.run(query, MAX_ROWS).await
}

pub async fn password_storage(server: &Server) -> Result<Storage> {
    let (_, is_mariadb) = version(server).await?;
    Ok(match server.engine() {
        Engine::Postgres => Storage::Scram,
        Engine::MySql if is_mariadb => Storage::Native,
        Engine::MySql => Storage::CachingSha2,
        other => bail!(said!("Swale cannot manage the users of %{other} yet", other = other.label())),
    })
}

/// A user that can log in and do nothing else yet.
pub fn create_user(engine: Engine, role: &Role, storage: Storage, password: &str) -> Result<Vec<Step>> {
    ensure!(!role.name.trim().is_empty(), said!("Give the user a name"));
    ensure!(
        engine != Engine::MySql || !role.host.is_empty(),
        said!("Say where the user connects from, or % for anywhere")
    );
    let (name, clause) = (role.reference(engine), password::clause(storage, password)?);
    Ok(vec![Step::quick(match engine {
        Engine::MySql => format!("CREATE USER {name} {clause}"),
        _ => format!("CREATE ROLE {name} LOGIN PASSWORD {clause}"),
    })])
}

pub fn change_password(engine: Engine, role: &Role, storage: Storage, password: &str) -> Result<Vec<Step>> {
    let (name, clause) = (role.reference(engine), password::clause(storage, password)?);
    Ok(vec![Step::quick(match engine {
        Engine::MySql => format!("ALTER USER {name} {clause}"),
        _ => format!("ALTER ROLE {name} PASSWORD {clause}"),
    })])
}

/// Fails on PostgreSQL while the user owns something or has rights in any database.
pub fn drop_user(engine: Engine, role: &Role) -> Vec<Step> {
    let kind = if engine == Engine::MySql { "USER" } else { "ROLE" };
    vec![Step::quick(format!("DROP {kind} {}", role.reference(engine)))]
}

/// What a right is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Database(String),
    Schema(String),
    /// Every table that is in the schema now. On MySQL that is the whole database, later tables included.
    AllTables(String),
    Table {
        schema: String,
        name: String,
    },
}

impl Scope {
    /// The rights that exist here.
    pub fn rights(&self, engine: Engine) -> &'static [&'static str] {
        const TABLE: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER"];
        const MYSQL: &[&str] = &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "CREATE",
            "DROP",
            "ALTER",
            "INDEX",
            "REFERENCES",
            "TRIGGER",
        ];
        match (engine, self) {
            (Engine::MySql, _) => MYSQL,
            (_, Self::Database(_)) => &["CONNECT", "CREATE", "TEMPORARY"],
            (_, Self::Schema(_)) => &["USAGE", "CREATE"],
            (_, Self::AllTables(_) | Self::Table { .. }) => TABLE,
        }
    }

    fn reference(&self, engine: Engine) -> String {
        match (engine, self) {
            (Engine::MySql, Self::Database(name) | Self::Schema(name) | Self::AllTables(name)) => {
                format!("{}.*", identifier(engine, &escape_wildcards(name)))
            }
            (_, Self::Database(name)) => format!("DATABASE {}", identifier(engine, name)),
            (_, Self::Schema(name)) => format!("SCHEMA {}", identifier(engine, name)),
            (_, Self::AllTables(name)) => format!("ALL TABLES IN SCHEMA {}", identifier(engine, name)),
            (_, Self::Table { schema, name }) => qualified(engine, schema, name),
        }
    }
}

/// In the name of a database a GRANT of MySQL reads `_` and `%` as wildcards, so `a_b` would also mean `axb`.
fn escape_wildcards(name: &str) -> String {
    name.replace('_', "\\_").replace('%', "\\%")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Given {
    Grant,
    Revoke,
}

pub fn change_rights(
    engine: Engine,
    given: Given,
    rights: &[&str],
    scope: &Scope,
    role: &Role,
) -> Result<Vec<Step>> {
    ensure!(!rights.is_empty(), said!("Choose at least one right"));
    let known = scope.rights(engine);
    if let Some(unknown) = rights.iter().find(|right| !known.contains(right)) {
        bail!(said!("%{unknown} is not a right here", unknown));
    }
    let (rights, object, role) = (rights.join(", "), scope.reference(engine), role.reference(engine));
    Ok(vec![Step::quick(match given {
        Given::Grant => format!("GRANT {rights} ON {object} TO {role}"),
        Given::Revoke => format!("REVOKE {rights} ON {object} FROM {role}"),
    })])
}

/// The user that Swale needs to show everything and change nothing. The strongest protection for production,
/// because then the server itself refuses.
pub struct ReadOnlyUser<'a> {
    pub role: &'a Role,
    pub password: &'a str,
    pub database: &'a str,
    /// Ignored on MySQL, where a database is a schema.
    pub schemas: &'a [String],
    /// Who creates the tables of the database, so later ones can be read too. Ignored on MySQL.
    pub owners: &'a [String],
}

pub fn create_read_only_user(engine: Engine, storage: Storage, user: &ReadOnlyUser) -> Result<Vec<Step>> {
    ensure!(!user.database.is_empty(), said!("Choose a database"));
    let mut steps = create_user(engine, user.role, storage, user.password)?;
    let role = user.role.reference(engine);
    if engine == Engine::MySql {
        let database = Scope::Database(user.database.to_owned()).reference(engine);
        steps.push(Step::quick(format!("GRANT SELECT, SHOW VIEW ON {database} TO {role}")));
        return Ok(steps);
    }
    ensure!(!user.schemas.is_empty(), said!("Choose at least one schema"));
    let database = identifier(engine, user.database);
    steps.push(Step::quick(format!("ALTER ROLE {role} SET default_transaction_read_only = on")));
    steps.push(Step::quick(format!("GRANT CONNECT ON DATABASE {database} TO {role}")));
    for schema in user.schemas {
        let schema = identifier(engine, schema);
        steps.push(Step::quick(format!("GRANT USAGE ON SCHEMA {schema} TO {role}")));
        steps.push(Step::quick(format!("GRANT SELECT ON ALL TABLES IN SCHEMA {schema} TO {role}")));
        for owner in user.owners {
            let owner = identifier(engine, owner);
            steps.push(Step::quick(format!(
                "ALTER DEFAULT PRIVILEGES FOR ROLE {owner} IN SCHEMA {schema} GRANT SELECT ON TABLES TO {role}"
            )));
        }
    }
    Ok(steps)
}

/// Rights that everyone has, so a read-only user has them too. Whole sentences for the screen.
pub async fn rights_of_everyone(server: &Server, schemas: &[String]) -> Result<Vec<String>> {
    if server.engine() != Engine::Postgres || schemas.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = schemas.iter().map(|schema| literal(Engine::Postgres, schema)).collect();
    // 0 is everyone.
    let query = format!(
        "SELECT n.nspname FROM pg_namespace n
         CROSS JOIN LATERAL aclexplode(coalesce(n.nspacl, acldefault('n', n.nspowner))) a
         WHERE n.nspname IN ({}) AND a.grantee = 0 AND a.privilege_type = 'CREATE' ORDER BY 1",
        names.join(", ")
    );
    let result = server.run(&query, MAX_ROWS).await?;
    let warnings = result.rows.into_iter().filter_map(|row| row.into_iter().next().flatten());
    Ok(warnings
        .map(|schema| tr!("Everyone may create tables in %{schema}, and so may this user.", schema))
        .collect())
}

/// Who owns the tables of these schemas, for `ReadOnlyUser::owners`.
pub async fn table_owners(server: &Server, schemas: &[String]) -> Result<Vec<String>> {
    if server.engine() != Engine::Postgres || schemas.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<String> = schemas.iter().map(|schema| literal(Engine::Postgres, schema)).collect();
    let query = format!(
        "SELECT DISTINCT pg_get_userbyid(c.relowner) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname IN ({}) AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
         UNION SELECT pg_get_userbyid(nspowner) FROM pg_namespace WHERE nspname IN ({0}) ORDER BY 1",
        names.join(", ")
    );
    let result = server.run(&query, MAX_ROWS).await?;
    Ok(result.rows.into_iter().filter_map(|row| row.into_iter().next().flatten()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mysql_grant_means_only_this_database() {
        let role = Role::new("o'neil", "10.0.%");
        let steps = change_rights(
            Engine::MySql,
            Given::Grant,
            &["SELECT"],
            &Scope::Database("my_shop".into()),
            &role,
        );
        assert_eq!(steps.unwrap()[0].statement, r"GRANT SELECT ON `my\_shop`.* TO 'o''neil'@'10.0.%'");
    }

    #[test]
    fn only_known_rights_reach_the_statement() {
        let role = Role::new("a", "");
        let scope = Scope::Schema("s".into());
        let change = |rights: &[&str]| change_rights(Engine::Postgres, Given::Revoke, rights, &scope, &role);
        assert_eq!(change(&["USAGE"]).unwrap()[0].statement, r#"REVOKE USAGE ON SCHEMA "s" FROM "a""#);
        assert!(change(&["ALL ON x TO y; DROP"]).is_err());
        assert!(change(&[]).is_err());
    }
}
