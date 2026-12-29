use super::{
    Check,
    Severity::{Advice, Urgent},
};

pub const CHECKS: &[Check] = &[
    Check {
        severity: Urgent,
        title: phrase!("A counter is almost full"),
        reason: phrase!("Inserts fail once an automatic number no longer fits its column."),
        statement: "
            select concat(table_name, '.', column_name),
                   concat(round(100 * auto_increment_ratio), '% of its numbers are used'),
                   null
            from sys.schema_auto_increment_columns
            where table_schema = database() and auto_increment_ratio > 0.7
            order by auto_increment_ratio desc",
    },
    Check {
        severity: Urgent,
        title: phrase!("Sessions are waiting for a lock"),
        reason: phrase!("They stay stuck until the session that holds the lock finishes."),
        statement: "
            select concat('Session ', waiting_pid),
                   concat('Waiting for session ', blocking_pid, ': ', coalesce(left(waiting_query, 120), '')),
                   concat('KILL QUERY ', blocking_pid, ';')
            from sys.innodb_lock_waits
            order by wait_started",
    },
    Check {
        severity: Advice,
        title: phrase!("A transaction has been open for long"),
        reason: phrase!("While it is open, old row versions pile up and its locks stay in place."),
        statement: "
            select concat('Session ', trx_mysql_thread_id),
                   concat('Open for ', timestampdiff(minute, trx_started, now()), ' minutes'),
                   concat('KILL ', trx_mysql_thread_id, ';')
            from information_schema.innodb_trx
            where trx_started < now() - interval 5 minute and trx_mysql_thread_id <> connection_id()
            order by trx_started",
    },
    Check {
        severity: Advice,
        title: phrase!("A table has no primary key"),
        reason: phrase!("Rows cannot be told apart, and replication slows down."),
        statement: "
            select tables.table_name, concat('About ', coalesce(tables.table_rows, 0), ' rows'), null
            from information_schema.tables as tables
            where tables.table_schema = database()
              and tables.table_type = 'BASE TABLE'
              and not exists (
                  select 1 from information_schema.table_constraints as constraints
                  where constraints.table_schema = tables.table_schema
                    and constraints.table_name = tables.table_name
                    and constraints.constraint_type = 'PRIMARY KEY'
              )
            order by tables.table_rows desc, tables.table_name",
    },
    Check {
        severity: Advice,
        title: phrase!("An index is covered by another"),
        reason: phrase!("The copy slows down every write and takes space for nothing."),
        statement: "
            select concat(table_name, '.', redundant_index_name),
                   concat('Covered by ', dominant_index_name),
                   sql_drop_index
            from sys.schema_redundant_indexes
            where table_schema = database()
            order by table_name, redundant_index_name",
    },
    Check {
        severity: Advice,
        title: phrase!("An index is never used"),
        reason: phrase!("Nothing has read it since the server started. Replicas count their own use, so look there too."),
        statement: "
            select concat(object_name, '.', index_name),
                   'Unused since the server started',
                   concat('ALTER TABLE `', replace(object_name, '`', '``'), '` DROP INDEX `',
                          replace(index_name, '`', '``'), '`;')
            from sys.schema_unused_indexes
            where object_schema = database()
            order by object_name, index_name",
    },
    Check {
        severity: Advice,
        title: phrase!("A table does not survive a crash safely"),
        reason: phrase!("Its storage engine has no transactions. InnoDB has."),
        statement: "
            select table_name,
                   concat('Uses ', engine),
                   concat('ALTER TABLE `', replace(table_name, '`', '``'), '` ENGINE = InnoDB;')
            from information_schema.tables
            where table_schema = database() and engine in ('MyISAM', 'Aria', 'CSV')
            order by table_name",
    },
    Check {
        severity: Advice,
        title: phrase!("A text column cannot store every character"),
        reason: phrase!("The old utf8 of MySQL has no room for emoji and some names. utf8mb4 has."),
        statement: "
            select concat(columns.table_name, '.', columns.column_name),
                   concat('Uses ', columns.character_set_name),
                   concat('ALTER TABLE `', replace(columns.table_name, '`', '``'), '` CONVERT TO CHARACTER SET utf8mb4;')
            from information_schema.columns as columns
            where columns.table_schema = database() and columns.character_set_name in ('utf8', 'utf8mb3')
            order by columns.table_name, columns.ordinal_position",
    },
];
