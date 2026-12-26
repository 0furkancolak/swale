//! Whether the login of a connection could change data. Said for production, where it should not be able to.

use crate::db::{Engine, Server};

/// None when the server does not say, or Swale does not know how to ask.
/// shortcut: PostgreSQL, MySQL and ClickHouse only, ask the other engines when people use them for production.
pub async fn can_write(server: &Server) -> Option<bool> {
    const ENOUGH_ROWS: usize = 1000;
    let question = match server.engine() {
        Engine::Postgres => {
            "SELECT rolsuper OR EXISTS (
                SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE c.relkind IN ('r', 'p') AND n.nspname NOT IN ('pg_catalog', 'information_schema')
                    AND has_table_privilege(c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE'))
             FROM pg_roles WHERE rolname = current_user"
        }
        Engine::MySql | Engine::ClickHouse => "SHOW GRANTS",
        _ => return None,
    };
    let answer = server.run(question, ENOUGH_ROWS).await.ok()?;
    let mut lines = answer.rows.iter().filter_map(|row| row.first()?.as_deref());
    match server.engine() {
        Engine::Postgres => lines.next().map(|answer| matches!(answer, "t" | "true")),
        _ => Some(lines.any(allows_writing)),
    }
}

/// A line of SHOW GRANTS, such as "GRANT SELECT, INSERT ON `shop`.* TO `app`@`%`".
fn allows_writing(grant: &str) -> bool {
    const WRITING: [&str; 9] =
        ["ALL", "ALL PRIVILEGES", "INSERT", "UPDATE", "DELETE", "DROP", "TRUNCATE", "ALTER", "CREATE"];
    let Some((rights, _)) = grant.strip_prefix("GRANT ").and_then(|rest| rest.split_once(" ON ")) else {
        return false;
    };
    // Rights on single columns name them in parentheses.
    rights.split(',').any(|right| WRITING.contains(&right.split('(').next().unwrap_or_default().trim()))
}

#[cfg(test)]
mod tests {
    use super::allows_writing;

    #[test]
    fn reads_what_a_grant_allows() {
        assert!(allows_writing("GRANT ALL PRIVILEGES ON `shop`.* TO `app`@`%`"));
        assert!(allows_writing("GRANT SELECT, UPDATE (`note`) ON `shop`.`orders` TO `app`@`%`"));
        assert!(!allows_writing("GRANT SELECT, SHOW VIEW ON `shop`.* TO `reader`@`%`"));
        assert!(!allows_writing("GRANT USAGE ON *.* TO `reader`@`%`"));
        assert!(!allows_writing("GRANT `updaters`@`%` TO `reader`@`%`"));
    }
}
