use super::{
    Check,
    Severity::{Advice, Urgent},
};

pub const CHECKS: &[Check] = &[
    Check {
        severity: Urgent,
        title: phrase!("Transaction numbers are running out"),
        reason: phrase!("PostgreSQL stops accepting writes when they are used up. VACUUM FREEZE makes room again."),
        statement: "
            select datname,
                   format('%s million of 2,147 million used', age(datfrozenxid) / 1000000),
                   'VACUUM (FREEZE, VERBOSE);'
            from pg_database
            where datallowconn and age(datfrozenxid) > 1000000000
            order by age(datfrozenxid) desc",
    },
    Check {
        severity: Urgent,
        title: phrase!("A counter is almost full"),
        reason: phrase!("Inserts fail once an automatic number no longer fits its column."),
        // The column can be narrower than its sequence, and then fills up first.
        statement: "
            select format('%I.%I.%I', table_schema.nspname, owner.relname, attribute.attname),
                   format('%s%% of its numbers are used', round(100.0 * last_value / highest)),
                   format('ALTER TABLE %I.%I ALTER COLUMN %I TYPE bigint; ALTER SEQUENCE %I.%I AS bigint;',
                          table_schema.nspname, owner.relname, attribute.attname, schemaname, sequencename)
            from pg_sequences
            join pg_class sequence on sequence.oid = format('%I.%I', schemaname, sequencename)::regclass
            join pg_depend on pg_depend.objid = sequence.oid and pg_depend.classid = 'pg_class'::regclass
                          and pg_depend.refclassid = 'pg_class'::regclass and pg_depend.deptype in ('a', 'i')
            join pg_class owner on owner.oid = pg_depend.refobjid
            join pg_namespace table_schema on table_schema.oid = owner.relnamespace
            join pg_attribute attribute on attribute.attrelid = owner.oid
                                       and attribute.attnum = pg_depend.refobjsubid
            cross join lateral (
                select least(max_value, case attribute.atttypid
                    when 'smallint'::regtype then 32767
                    when 'integer'::regtype then 2147483647
                    else max_value end) as highest
            ) as limits
            where not cycle and last_value > 0.7 * highest
            order by last_value / highest::numeric desc",
    },
    Check {
        severity: Urgent,
        title: phrase!("Sessions are waiting for a lock"),
        reason: phrase!("They stay stuck until the session that holds the lock finishes."),
        statement: "
            select format('Session %s', pid),
                   format('Waiting for session %s: %s',
                          array_to_string(pg_blocking_pids(pid), ', '), left(query, 120)),
                   (select string_agg(format('SELECT pg_cancel_backend(%s);', blocker), ' ')
                    from unnest(pg_blocking_pids(pid)) as blocker)
            from pg_stat_activity
            where cardinality(pg_blocking_pids(pid)) > 0
            order by query_start",
    },
    Check {
        severity: Urgent,
        title: phrase!("An index is broken"),
        reason: phrase!("A failed CREATE INDEX CONCURRENTLY left it behind. Writes pay for it, and queries cannot use it."),
        statement: "
            select format('%I.%I', nspname, index.relname),
                   format('On %s', indrelid::regclass),
                   format('REINDEX INDEX CONCURRENTLY %I.%I;', nspname, index.relname)
            from pg_index
            join pg_class index on index.oid = indexrelid
            join pg_namespace on pg_namespace.oid = index.relnamespace
            where not indisvalid
              and index.relkind = 'i'
              and not exists (select from pg_stat_progress_create_index progress where progress.index_relid = indexrelid)
            order by 1",
    },
    Check {
        severity: Advice,
        title: phrase!("A transaction has been open for long"),
        reason: phrase!("While it is open, deleted rows cannot be cleaned up and its locks stay in place."),
        statement: "
            select format('Session %s', pid),
                   format('%s, open for %s minutes: %s', state,
                          round(extract(epoch from now() - xact_start) / 60), left(query, 120)),
                   format('SELECT pg_terminate_backend(%s);', pid)
            from pg_stat_activity
            where backend_type = 'client backend'
              and xact_start < now() - interval '5 minutes'
              and pid <> pg_backend_pid()
            order by xact_start",
    },
    Check {
        severity: Advice,
        title: phrase!("A table has no primary key"),
        reason: phrase!("Rows cannot be told apart, and logical replication cannot update or delete them."),
        statement: "
            select format('%I.%I', nspname, relname),
                   case when reltuples < 0 then 'Row count unknown'
                        else format('About %s rows', reltuples::bigint) end,
                   null
            from pg_class
            join pg_namespace on pg_namespace.oid = relnamespace
            where relkind in ('r', 'p')
              and not relispartition
              and nspname <> 'information_schema' and nspname not like 'pg\\_%'
              and not exists (select from pg_index where indrelid = pg_class.oid and indisprimary)
            order by reltuples desc, 1",
    },
    Check {
        severity: Advice,
        title: phrase!("A foreign key has no index"),
        reason: phrase!("Every delete or key change in the referenced table reads this whole table."),
        // An index helps when its first columns are the key's columns, in any order.
        statement: "
            select format('%I.%I', nspname, relname),
                   format('%s, on %s', conname, columns),
                   format('CREATE INDEX CONCURRENTLY ON %I.%I (%s);', nspname, relname, columns)
            from pg_constraint
            join pg_class on pg_class.oid = conrelid
            join pg_namespace on pg_namespace.oid = relnamespace
            cross join lateral (
                select string_agg(quote_ident(attname), ', ' order by position) as columns
                from unnest(conkey) with ordinality as key(number, position)
                join pg_attribute on attrelid = conrelid and attnum = number
            ) as key
            where contype = 'f'
              and conparentid = 0
              and not exists (
                  select from pg_index
                  where indrelid = conrelid
                    and indisvalid
                    and indpred is null
                    and conkey <@ (indkey::int2[])[0:cardinality(conkey) - 1]
              )
            order by reltuples desc, 1, 2",
    },
    Check {
        severity: Advice,
        title: phrase!("Two indexes are the same"),
        reason: phrase!("The copy slows down every write and takes space for nothing."),
        // Keeps the one that backs a constraint, else the older one.
        statement: "
            select format('%I.%I', nspname, index.relname),
                   format('Same as %s, %s', first_index::regclass, pg_size_pretty(pg_relation_size(indexrelid))),
                   format('DROP INDEX CONCURRENTLY %I.%I;', nspname, index.relname)
            from (
                select indexrelid, indisunique, first_value(indexrelid) over (
                    partition by indrelid, indkey::text, indclass::text, indcollation::text, indoption::text,
                                 pg_get_expr(indexprs, indrelid), pg_get_expr(indpred, indrelid),
                                 (select relam from pg_class where oid = indexrelid)
                    order by indisprimary desc, indisunique desc, indexrelid
                ) as first_index
                from pg_index
                where indisvalid
            ) as numbered
            join pg_class index on index.oid = indexrelid
            join pg_namespace on pg_namespace.oid = index.relnamespace
            where indexrelid <> first_index
              and nspname <> 'information_schema' and nspname not like 'pg\\_%'
              and not index.relispartition
              and not exists (select from pg_constraint where conindid = indexrelid)
            order by pg_relation_size(indexrelid) desc",
    },
    Check {
        severity: Advice,
        title: phrase!("An index is never used"),
        reason: phrase!("Nothing has read it since the statistics began. Replicas count their own use, so look there too."),
        statement: "
            select format('%I.%I', schemaname, indexrelname),
                   format('%s, on %I', pg_size_pretty(pg_relation_size(indexrelid)), relname),
                   format('DROP INDEX CONCURRENTLY %I.%I;', schemaname, indexrelname)
            from pg_stat_user_indexes
            join pg_index using (indexrelid)
            where idx_scan = 0
              and not indisunique
              and pg_relation_size(indexrelid) > 1024 * 1024
              and not exists (select from pg_constraint where conindid = indexrelid)
            order by pg_relation_size(indexrelid) desc",
    },
    Check {
        severity: Advice,
        title: phrase!("A large table is often read from start to end"),
        reason: phrase!("Queries that need a few of its rows may be missing an index."),
        statement: "
            select format('%I.%I', schemaname, relname),
                   format('%s full reads of about %s rows, %s by index', seq_scan, n_live_tup, coalesce(idx_scan, 0)),
                   null
            from pg_stat_user_tables
            where n_live_tup > 100000
              and seq_scan > 100
              and seq_scan > coalesce(idx_scan, 0)
            order by seq_tup_read desc",
    },
    Check {
        severity: Advice,
        title: phrase!("A table is full of deleted rows"),
        reason: phrase!("They take space and slow down reads until a vacuum clears them."),
        statement: "
            select format('%I.%I', schemaname, relname),
                   format('%s deleted, %s live', n_dead_tup, n_live_tup),
                   format('VACUUM (ANALYZE) %I.%I;', schemaname, relname)
            from pg_stat_user_tables
            where n_dead_tup > 10000
              and n_dead_tup > 0.2 * n_live_tup
            order by n_dead_tup desc",
    },
    Check {
        severity: Advice,
        title: phrase!("A table has never been analyzed"),
        reason: phrase!("Without statistics the planner guesses, and can choose slow plans."),
        statement: "
            select format('%I.%I', schemaname, relname),
                   format('About %s rows', n_live_tup),
                   format('ANALYZE %I.%I;', schemaname, relname)
            from pg_stat_user_tables
            where n_live_tup > 1000
              and last_analyze is null
              and last_autoanalyze is null
            order by n_live_tup desc",
    },
    Check {
        severity: Advice,
        title: phrase!("A constraint was never checked on old rows"),
        reason: phrase!("Rows that break it may already be in the table."),
        statement: "
            select format('%I.%I', nspname, relname),
                   conname::text,
                   format('ALTER TABLE %I.%I VALIDATE CONSTRAINT %I;', nspname, relname, conname)
            from pg_constraint
            join pg_class on pg_class.oid = conrelid
            join pg_namespace on pg_namespace.oid = relnamespace
            where not convalidated
            order by 1, 2",
    },
];
