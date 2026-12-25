//! Guarded SQL cannot shadow, index or attach triggers to the crate's
//! bookkeeping tables, neither directly nor through a trigger it creates.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::params;

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::COLUMN_HLCS_COLUMN;
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_CRDT_DIRTY_TABLES};

const ITEMS: &str = "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT);";
const SCHEMA: GuardedWriteOptions = GuardedWriteOptions {
    schema_mode: true,
    local: false,
};

fn open() -> (Fixture, Database) {
    let fx = Fixture::with_source(source(&[("0001_items", ITEMS)]));
    let db = Database::open(fx.config.clone()).unwrap();
    (fx, db)
}

fn allow_all() -> SqlGuard {
    SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    }
}

fn guarded(db: &Database, sql: &str) -> crate::Result<usize> {
    db.write_guarded(&allow_all(), |tx| tx.execute(sql, params![]))
}

#[test]
fn guarded_sql_cannot_create_objects_on_bookkeeping_tables() {
    let mut allowed = Vec::new();
    for sql in [
        format!("CREATE TEMP TABLE {TABLE_CRDT_CONFIGS} (key TEXT, type TEXT, value TEXT)"),
        format!("CREATE UNIQUE INDEX x ON {TABLE_CRDT_DIRTY_TABLES} (last_modified)"),
        format!("CREATE TEMP VIEW {TABLE_CRDT_CONFIGS} AS SELECT 1 AS key"),
    ] {
        let (_fx, db) = open();
        let result = guarded(&db, &sql);
        if result.is_ok() {
            allowed.push(sql);
        }
    }
    assert!(allowed.is_empty(), "{allowed:#?}");
}

#[test]
fn a_trigger_created_by_guarded_sql_cannot_switch_off_stamping() {
    let (_fx, db) = open();
    let created = guarded(
        &db,
        &format!(
            "CREATE TRIGGER evil AFTER INSERT ON items BEGIN \
             UPDATE {TABLE_CRDT_CONFIGS} SET value = '0' WHERE key = 'triggers_enabled'; END"
        ),
    );

    for id in ["a", "b"] {
        db.write(|tx| tx.execute("INSERT INTO items (id, body) VALUES (?1, 'x')", params![id]))
            .unwrap();
    }
    let tracked: Vec<Option<String>> = db
        .read(|conn| {
            let sql = format!("SELECT {COLUMN_HLCS_COLUMN} FROM items ORDER BY id");
            Ok(conn.query_map(&sql, [], |row| row.get(0))?)
        })
        .unwrap();

    assert!(
        created.is_err(),
        "trigger accepted; column HLCs of the rows written after: {tracked:?}"
    );
}

#[test]
fn guarded_sql_cannot_rename_a_table_to_a_bookkeeping_name() {
    let (_fx, db) = open();
    // A temp table, so that SQLite itself has no reason to refuse the name.
    guarded(&db, "CREATE TEMP TABLE mine_no_sync (a TEXT)").unwrap();
    for name in [
        TABLE_CRDT_CONFIGS.to_string(),
        format!("\"{}\"", TABLE_CRDT_DIRTY_TABLES.to_uppercase()),
    ] {
        let sql = format!("ALTER TABLE temp.mine_no_sync RENAME TO {name}");
        let result = db.write_guarded_with(&allow_all(), SCHEMA, |tx| tx.execute(&sql, params![]));
        let message = format!("{result:?}");
        assert!(message.contains("bookkeeping table"), "{name}: {message}");
    }
    guarded(&db, "ALTER TABLE temp.mine_no_sync RENAME TO other_no_sync").unwrap();
}

#[test]
fn guarded_triggers_cannot_write_bookkeeping_tables_or_sign() {
    let configs = TABLE_CRDT_CONFIGS;
    let sign = "haex_sign_column('items', 'body', '1/aa', 'forged', 'id', 's')";
    let (_fx, db) = open();
    let mut allowed = Vec::new();
    for sql in [
        format!("CREATE TEMP TRIGGER t AFTER INSERT ON items BEGIN DELETE FROM {configs}; END"),
        format!(
            "CREATE TRIGGER t AFTER INSERT ON items BEGIN SELECT 1; \
             INSERT OR REPLACE INTO main.\"{}\" (key) VALUES ('x'); END",
            configs.to_uppercase()
        ),
        format!(
            "CREATE TRIGGER t AFTER INSERT ON items BEGIN \
             /* c */ UPDATE OR IGNORE `{configs}` SET value = '0'; END"
        ),
        format!("CREATE TRIGGER t AFTER INSERT ON items BEGIN SELECT {sign}; END"),
        format!("CREATE TRIGGER t AFTER INSERT ON items WHEN {sign} IS NULL BEGIN SELECT 1; END"),
        "CREATE TRIGGER t AFTER INSERT ON items BEGIN UPDATE items SET body = \
             (SELECT \"HAEX_SIGN_COLUMN\"('items', 'body', '1/aa', 'f', 'id', 's')); END"
            .to_string(),
        format!("CREATE VIEW v AS SELECT {sign} AS s"),
        format!("CREATE TEMP VIEW v AS SELECT (SELECT {sign}) AS s"),
        "CREATE TRIGGER t AFTER INSERT ON items BEGIN \
             SELECT * FROM (SELECT 1) AS z_dirty_a; END"
            .to_string(),
    ] {
        if guarded(&db, &sql).is_ok() {
            allowed.push(sql);
        }
    }
    assert!(allowed.is_empty(), "{allowed:#?}");
}

#[test]
fn guarded_triggers_and_views_cannot_read_the_conflict_log() {
    let (_fx, db) = open();
    guarded(&db, "CREATE TABLE out_no_sync (v TEXT)").unwrap();
    let mut allowed = Vec::new();
    for sql in [
        "CREATE TRIGGER t AFTER INSERT ON items BEGIN \
         INSERT INTO out_no_sync (v) SELECT value FROM haex_conflicts; END",
        "CREATE TRIGGER t AFTER INSERT ON items BEGIN \
         UPDATE out_no_sync SET v = (SELECT value FROM main.\"HAEX_Conflicts\"); END",
        "CREATE TRIGGER t AFTER INSERT ON items \
         WHEN EXISTS (SELECT 1 FROM haex_conflicts) BEGIN SELECT 1; END",
        "CREATE TRIGGER t AFTER INSERT ON items \
         BEGIN DELETE FROM out_no_sync WHERE v IN haex_conflicts; END",
        "CREATE VIEW v AS SELECT i.id FROM items i JOIN haex_conflicts c ON 1",
        "CREATE TEMP VIEW v AS WITH a AS (SELECT * FROM haex_conflicts) SELECT * FROM a",
    ] {
        // SQLite's own `IN table` does not parse, which refuses it as well.
        let outcome = format!("{:?}", guarded(&db, sql));
        if !outcome.contains("conflict log") && !outcome.contains("ParserError") {
            allowed.push(format!("{sql}: {outcome}"));
        }
    }
    assert!(allowed.is_empty(), "{allowed:#?}");
}

#[test]
fn guarded_triggers_writing_the_callers_tables_and_trusted_migrations_still_work() {
    let (_fx, db) = open();
    guarded(&db, "CREATE TABLE log_no_sync (id TEXT)").unwrap();
    guarded(
        &db,
        "CREATE TRIGGER mine AFTER INSERT ON items WHEN NEW.body IS NOT NULL BEGIN \
         INSERT INTO log_no_sync (id) VALUES (NEW.id); \
         UPDATE log_no_sync SET id = id WHERE id IN (SELECT id FROM items); \
         INSERT INTO LOG_NO_SYNC VALUES (NEW.id); \
         DELETE FROM log_no_sync WHERE id = ''; END",
    )
    .unwrap();
    // The CRDT triggers the insert fires still write the delete log and sign.
    guarded(&db, "INSERT INTO items (id, body) VALUES ('a', 'x')").unwrap();
    guarded(&db, "DELETE FROM items WHERE id = 'a'").unwrap();
    guarded(&db, "DROP TRIGGER mine").unwrap();
    guarded(&db, "CREATE INDEX items_body ON items (body)").unwrap();
    guarded(&db, "DROP INDEX items_body").unwrap();
}

#[test]
fn caller_sql_cannot_bind_the_trigger_prefix_however_it_is_written() {
    let (_fx, db) = open();
    let mut allowed = Vec::new();
    for sql in [
        "WITH \"Z_Dirty_a\" AS (SELECT 1) SELECT * FROM \"Z_Dirty_a\"",
        "WITH [z_dirty_a] AS (SELECT 1) SELECT * FROM [z_dirty_a]",
        "WITH `z_dirty_a` AS (SELECT 1) SELECT * FROM `z_dirty_a`",
        "WITH 'z_dirty_a' AS (SELECT 1) SELECT * FROM z_dirty_a",
        "/* x */ WITH -- y\n z_dirty_a /* z */ AS (SELECT 1) SELECT * FROM z_dirty_a",
        "SELECT * FROM (SELECT 1) z_dirty_a",
        "SELECT * FROM items AS z_dirty_a",
        "SELECT (SELECT 1 FROM (SELECT 1) AS z_dirty_a)",
        "SELECT * FROM items WHERE id IN (WITH z_dirty_a AS (SELECT 1) SELECT * FROM z_dirty_a)",
        "INSERT INTO items (id) WITH z_dirty_a AS (SELECT 'q') SELECT * FROM z_dirty_a",
        "CREATE VIEW v AS WITH z_dirty_a AS (SELECT 1) SELECT * FROM z_dirty_a",
    ] {
        let plain = db.write(|tx| tx.execute(sql, params![]));
        let message = format!("{plain:?}");
        if !message.contains("reserved CRDT trigger prefix") {
            allowed.push(format!("{sql}: {message}"));
        }
    }
    assert!(allowed.is_empty(), "{allowed:#?}");
    db.write(|tx| {
        tx.query_map(
            "WITH z_dirt AS (SELECT 'z_dirty_a' AS z_dirty_b) SELECT * FROM z_dirt",
            params![],
            |row| row.get::<_, String>(0),
        )
    })
    .unwrap();
}

#[test]
fn guarded_triggers_cannot_write_the_crdt_columns_of_a_synced_table() {
    let (_fx, db) = open();
    let mut allowed = Vec::new();
    for body in [
        format!(
            "UPDATE items SET {COLUMN_HLCS_COLUMN} = '{{\"body\":\"9/aa\"}}' WHERE id = NEW.id"
        ),
        format!(
            "UPDATE items SET (body, \"{}\") = ('x', '9/aa')",
            COLUMN_HLCS_COLUMN.to_uppercase()
        ),
        "INSERT INTO items (id, haex_hlc_no_sync) VALUES ('b', '9/aa')".to_string(),
        "INSERT INTO items (id) VALUES ('b') ON CONFLICT (id) \
         DO UPDATE SET haex_column_sigs_no_sync = '{}'"
            .to_string(),
        "INSERT INTO items VALUES ('b', 'x', '9/aa', '{}', '{}')".to_string(),
    ] {
        let sql = format!("CREATE TRIGGER t AFTER INSERT ON items BEGIN {body}; END");
        if guarded(&db, &sql).is_ok() {
            allowed.push(sql);
            guarded(&db, "DROP TRIGGER t").unwrap();
        }
    }
    assert!(allowed.is_empty(), "{allowed:#?}");
    // A device-local table has no CRDT columns, so no column list is needed.
    guarded(&db, "CREATE TABLE log_no_sync (id TEXT)").unwrap();
    guarded(
        &db,
        "CREATE TRIGGER t AFTER INSERT ON items BEGIN INSERT INTO log_no_sync VALUES (NEW.id); END",
    )
    .unwrap();
}
