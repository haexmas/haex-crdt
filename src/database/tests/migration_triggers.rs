//! A table created by a migration that runs after the trigger version was
//! already stored must still get its CRDT triggers: on reopen, and through
//! the public `apply_migrations`. A table definition the CRDT transform
//! cannot parse fails the migration instead of creating an unsynced table.
//! Deletes a migration makes are logged and stamped like its inserts, and a
//! migration runs with foreign keys off and a `foreign_key_check` at the end.

use std::sync::{Arc, Mutex};

use super::super::*;
use super::{source, Fixture};
use crate::migration::{MigrationName, MigrationSource};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const NOTES: (&str, &str) = (
    "0002_notes",
    "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
);

fn trigger_count(db: &Database, table: &str) -> i64 {
    db.with_locked_conn(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1",
            [table],
            |r| r.get(0),
        )
        .map_err(crate::Error::from)
    })
    .unwrap()
}

fn insert_note(db: &Database) {
    db.write(|tx| tx.execute("INSERT INTO notes (id, body) VALUES ('n1', 'x')", &[]))
        .unwrap();
}

#[test]
fn table_created_by_a_later_migration_gets_triggers_on_reopen() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    drop(Database::open(fx.config.clone()).unwrap());

    let db = Database::open(DatabaseConfig {
        create_if_missing: false,
        migration_source: source(&[ITEMS, NOTES]),
        ..fx.config
    })
    .unwrap();

    assert_eq!(trigger_count(&db, "notes"), 3);
    insert_note(&db);
    assert!(db
        .scan_dirty_tables()
        .unwrap()
        .contains(&"notes".to_string()));
}

struct GrowingSource(Mutex<Vec<(&'static str, &'static str)>>);

impl MigrationSource for GrowingSource {
    fn load_migration(&self, name: &MigrationName) -> crate::Result<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|(n, _)| *n == name.0)
            .map(|(_, sql)| (*sql).to_string())
            .ok_or_else(|| crate::Error::MigrationMissingFromSource {
                journal: crate::error::MigrationJournal::ConsumerOwned,
                name: name.0.clone(),
            })
    }

    fn list_migrations(&self) -> crate::Result<Vec<MigrationName>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| MigrationName::from(*n))
            .collect())
    }
}

#[test]
fn apply_migrations_installs_triggers_on_tables_it_created() {
    let growing = Arc::new(GrowingSource(Mutex::new(vec![ITEMS])));
    let fx = Fixture::with_source(growing.clone());
    let db = Database::open(fx.config).unwrap();
    assert_eq!(trigger_count(&db, "items"), 3);

    growing.0.lock().unwrap().push(NOTES);
    db.apply_migrations().unwrap();

    assert_eq!(trigger_count(&db, "notes"), 3);
    insert_note(&db);
    assert!(db
        .scan_dirty_tables()
        .unwrap()
        .contains(&"notes".to_string()));
}

#[test]
fn apply_migrations_stamps_rows_its_migrations_seeded() {
    let growing = Arc::new(GrowingSource(Mutex::new(vec![ITEMS])));
    let fx = Fixture::with_source(growing.clone());
    let db = Database::open(fx.config).unwrap();

    growing.0.lock().unwrap().push((
        "0002_seeded_notes",
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT);
--> statement-breakpoint
INSERT INTO notes (id, body) VALUES ('n1', 'seed');",
    ));
    db.apply_migrations().unwrap();

    let changes = db
        .scan_table_for_local_changes("notes", None, crate::crdt::scanner::ScanFilters::default())
        .unwrap();
    assert!(
        changes.iter().any(|c| c.column_name == "body"),
        "the seeded row must ship; got {changes:?}"
    );
}

#[test]
fn create_table_the_transform_cannot_parse_fails_the_migration() {
    let fx = Fixture::with_source(source(&[(
        "0001_strict",
        "CREATE TABLE strict_items (id TEXT PRIMARY KEY NOT NULL, title TEXT) WITHOUT ROWID, STRICT;",
    )]));
    let err = Database::open(fx.config.clone())
        .err()
        .expect("open must fail");
    assert!(
        matches!(
            err,
            crate::Error::Database(crate::db::error::DatabaseError::ParseError { .. })
        ),
        "got {err:?}"
    );
}

fn reopen_with(
    fx: Fixture,
    migrations: &[(&'static str, &'static str)],
) -> crate::Result<Database> {
    Database::open(DatabaseConfig {
        create_if_missing: false,
        migration_source: source(migrations),
        ..fx.config
    })
}

fn count(db: &Database, sql: &str) -> i64 {
    db.with_locked_conn(|conn| {
        conn.query_row(sql, [], |r| r.get(0))
            .map_err(crate::Error::from)
    })
    .unwrap()
}

#[test]
fn a_later_migration_that_deletes_synced_rows_logs_stamped_deletes() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[]))
        .unwrap();
    drop(db);

    // The delete trigger runs before the HLC is initialized on open.
    let db = reopen_with(fx, &[ITEMS, ("0002_purge", "DELETE FROM items;")]).unwrap();

    assert_eq!(count(&db, "SELECT COUNT(*) FROM items"), 0);
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM haex_deleted_rows \
             WHERE haex_hlc_no_sync IS NOT NULL \
             AND json_extract(haex_column_hlcs_no_sync, '$.row_pks') IS NOT NULL"
        ),
        1,
        "the delete must be logged and stamped so it ships"
    );
}

#[test]
fn a_row_a_migration_deletes_and_inserts_again_reaches_a_peer() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[]))
        .unwrap();
    let peer = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    peer.apply_remote_changes(local_changes(&db)).unwrap();
    drop(db);

    let db = reopen_with(
        fx,
        &[
            ITEMS,
            (
                "0002_reseed",
                "DELETE FROM items WHERE id = 'a';\n--> statement-breakpoint\n\
                 INSERT INTO items (id, title) VALUES ('a', 'y');",
            ),
        ],
    )
    .unwrap();
    peer.apply_remote_changes(local_changes(&db)).unwrap();

    assert_eq!(
        count(
            &peer,
            "SELECT COUNT(*) FROM items WHERE id = 'a' AND title = 'y'"
        ),
        1,
        "the reinserted row must not be shadowed by its own tombstone"
    );
}

fn local_changes(db: &Database) -> Vec<crate::crdt::scanner::ColumnChange> {
    ["haex_deleted_rows", "items"]
        .into_iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(
                table,
                None,
                crate::crdt::scanner::ScanFilters::default(),
            )
            .unwrap()
        })
        .collect()
}

const TAGS: (&str, &str) = (
    "0002_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, \
     item_id TEXT REFERENCES items(id) ON DELETE CASCADE, label TEXT);",
);

fn store_with_a_tagged_item() -> Fixture {
    let fx = Fixture::with_source(source(&[ITEMS, TAGS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[])?;
        tx.execute(
            "INSERT INTO tags (id, item_id, label) VALUES ('t', 'a', 'l')",
            &[],
        )
    })
    .unwrap();
    fx
}

#[test]
fn a_table_rebuild_migration_does_not_cascade_into_child_tables() {
    let fx = store_with_a_tagged_item();

    // Drizzle's rebuild: the PRAGMAs are no-ops inside the transaction.
    let db = reopen_with(
        fx,
        &[
            ITEMS,
            TAGS,
            (
                "0003_rebuild_items",
                "PRAGMA foreign_keys=OFF;
--> statement-breakpoint
CREATE TABLE __new_items (id TEXT PRIMARY KEY NOT NULL, title TEXT, extra TEXT);
--> statement-breakpoint
INSERT INTO __new_items (id, title) SELECT id, title FROM items;
--> statement-breakpoint
DROP TABLE items;
--> statement-breakpoint
ALTER TABLE __new_items RENAME TO items;
--> statement-breakpoint
PRAGMA foreign_keys=ON;",
            ),
        ],
    )
    .unwrap();

    assert_eq!(count(&db, "SELECT COUNT(*) FROM tags"), 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM haex_deleted_rows"), 0);
}

#[test]
fn a_migration_that_orphans_a_row_fails_the_foreign_key_check() {
    let fx = store_with_a_tagged_item();

    let err = reopen_with(
        fx,
        &[
            ITEMS,
            TAGS,
            (
                "0003_orphan",
                "INSERT INTO tags (id, item_id) VALUES ('t2', 'missing');",
            ),
        ],
    )
    .err()
    .expect("open must fail");
    assert!(
        matches!(
            err,
            crate::Error::Database(crate::db::error::DatabaseError::ForeignKeyCheckFailed { .. })
        ),
        "got {err:?}"
    );
}
