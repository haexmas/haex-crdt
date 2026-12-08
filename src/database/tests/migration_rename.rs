//! A consumer migration that renames a synced table: the signature of a
//! value covers its table's name, so every value the table ships must
//! verify under the new name afterwards, and writes to it sign under the
//! new name (spec 003).

use rusqlite::Transaction;
use uuid::Uuid;

use super::super::*;
use super::held_support::GrowingSource;
use super::resend_support::{verifies, write};
use super::{source, Fixture};
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::db::error::DatabaseError;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const RENAME: (&str, &str) = ("0002_things", "ALTER TABLE items RENAME TO things;");

fn shipped(db: &Database, table: &str) -> Vec<ColumnChange> {
    db.scan_table_for_local_changes(table, None, ScanFilters::default())
        .unwrap()
}

fn assert_all_verify(db: &Database, table: &str) {
    for change in shipped(db, table) {
        assert!(
            verifies(&change),
            "`{table}.{}` does not verify",
            change.column_name
        );
    }
}

/// The names of the crate's triggers on `table`.
fn triggers(db: &Database, table: &str) -> Vec<String> {
    db.with_locked_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'trigger' \
                 AND tbl_name = ?1 ORDER BY name",
            )
            .map_err(DatabaseError::from)?;
        let names = stmt
            .query_map([table], |row| row.get(0))
            .map_err(DatabaseError::from)?
            .collect::<rusqlite::Result<Vec<String>>>()
            .map_err(DatabaseError::from)?;
        Ok(names)
    })
    .unwrap()
}

/// A store whose `items` holds one row, closed again.
fn store_with_one_item(extra: &[(&str, &str)]) -> Fixture {
    let mut migrations = vec![ITEMS];
    migrations.extend_from_slice(extra);
    let fx = Fixture::with_source(source(&migrations));
    let db = Database::open(fx.config.clone()).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    assert_all_verify(&db, "items");
    fx
}

#[test]
fn the_values_of_a_table_a_migration_renamed_on_open_still_verify() {
    let mut fx = store_with_one_item(&[]);
    fx.config.migration_source = source(&[ITEMS, RENAME]);
    let db = Database::open(fx.config.clone()).unwrap();

    // Each column as it is stored, and once more as a resend.
    assert_eq!(shipped(&db, "things").len(), 4);
    assert_all_verify(&db, "things");
    assert_eq!(
        triggers(&db, "things"),
        [
            "z_dirty_things_delete",
            "z_dirty_things_insert",
            "z_dirty_things_update"
        ]
    );

    write(&db, "UPDATE things SET title = 'new' WHERE id = 'a'");
    write(
        &db,
        "INSERT INTO things (id, title, body) VALUES ('b', 't', 'b')",
    );
    assert_all_verify(&db, "things");
}

struct FailingBootstrap;

impl crate::DatabaseBootstrap for FailingBootstrap {
    fn bootstrap(&self, _tx: &Transaction<'_>) -> crate::error::Result<Uuid> {
        Err(DatabaseError::ValidationError {
            reason: "test: bootstrap fails".to_string(),
        }
        .into())
    }
}

#[test]
fn an_open_that_fails_after_the_rename_leaves_the_signing_to_the_next() {
    let mut fx = store_with_one_item(&[]);
    fx.config.migration_source = source(&[ITEMS, RENAME]);
    let bootstrap = std::mem::replace(&mut fx.config.bootstrap, Arc::new(FailingBootstrap));
    assert!(Database::open(fx.config.clone()).is_err());

    fx.config.bootstrap = bootstrap;
    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(shipped(&db, "things").len(), 4);
    assert_all_verify(&db, "things");
}

#[test]
fn a_table_renamed_to_a_name_that_was_in_use_is_signed_again() {
    const ARCHIVE: (&str, &str) = (
        "0002_archive",
        "CREATE TABLE archive (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
    );
    const REPLACE: (&str, &str) = (
        "0003_replace",
        "DROP TABLE archive;\n--> statement-breakpoint\nALTER TABLE items RENAME TO archive;",
    );
    let mut fx = store_with_one_item(&[ARCHIVE]);
    fx.config.migration_source = source(&[ITEMS, ARCHIVE, REPLACE]);
    let db = Database::open(fx.config.clone()).unwrap();

    assert_eq!(shipped(&db, "archive").len(), 4);
    assert_all_verify(&db, "archive");
}

#[test]
fn a_new_table_under_the_old_name_gets_triggers_of_its_own() {
    const REUSE: (&str, &str) = (
        "0002_reuse",
        "ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
         CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
    );
    let mut fx = store_with_one_item(&[]);
    fx.config.migration_source = source(&[ITEMS, REUSE]);
    let db = Database::open(fx.config.clone()).unwrap();

    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('c', 't', 'b')",
    );
    write(&db, "UPDATE things SET title = 'new' WHERE id = 'a'");
    assert_eq!(shipped(&db, "items").len(), 2);
    assert_all_verify(&db, "items");
    assert_all_verify(&db, "things");
}

#[test]
fn a_rebuild_under_the_same_name_is_not_signed_again() {
    const REBUILD: (&str, &str) = (
        "0002_rebuild",
        "CREATE TABLE items_new (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);\n--> statement-breakpoint\n\
         INSERT INTO items_new SELECT * FROM items;\n--> statement-breakpoint\n\
         DROP TABLE items;\n--> statement-breakpoint\n\
         ALTER TABLE items_new RENAME TO items;",
    );
    let mut fx = store_with_one_item(&[]);
    fx.config.migration_source = source(&[ITEMS, REBUILD]);
    let db = Database::open(fx.config.clone()).unwrap();

    // Stored values only: the signatures were made for `items` already.
    assert_eq!(shipped(&db, "items").len(), 2);
    assert_all_verify(&db, "items");
}

#[test]
fn a_table_apply_migrations_renamed_takes_writes_under_its_new_name() {
    let growing = GrowingSource::with(&[ITEMS]);
    let fx = Fixture::with_source(growing.clone());
    let db = Database::open(fx.config.clone()).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );

    growing.add(RENAME.0, RENAME.1);
    db.apply_migrations().unwrap();

    assert_eq!(
        triggers(&db, "things"),
        [
            "z_dirty_things_delete",
            "z_dirty_things_insert",
            "z_dirty_things_update"
        ]
    );
    write(&db, "UPDATE things SET title = 'new' WHERE id = 'a'");
    assert_all_verify(&db, "things");
}

#[test]
fn two_tables_that_swap_names_are_both_signed_again() {
    const NOTES: (&str, &str) = (
        "0002_notes",
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
    );
    const SWAP: (&str, &str) = (
        "0003_swap",
        "ALTER TABLE items RENAME TO spare;\n--> statement-breakpoint\n\
         ALTER TABLE notes RENAME TO items;\n--> statement-breakpoint\n\
         ALTER TABLE spare RENAME TO notes;",
    );
    let mut fx = store_with_one_item(&[NOTES]);
    {
        let db = Database::open(fx.config.clone()).unwrap();
        write(
            &db,
            "INSERT INTO notes (id, title, body) VALUES ('n', 't', 'b')",
        );
    }
    fx.config.migration_source = source(&[ITEMS, NOTES, SWAP]);
    let db = Database::open(fx.config.clone()).unwrap();

    for table in ["items", "notes"] {
        assert_eq!(shipped(&db, table).len(), 4, "{table}");
        assert_all_verify(&db, table);
    }
}

#[test]
fn apply_migrations_signs_a_table_renamed_to_a_name_that_was_in_use() {
    const ARCHIVE: (&str, &str) = (
        "0002_archive",
        "CREATE TABLE archive (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
    );
    let growing = GrowingSource::with(&[ITEMS, ARCHIVE]);
    let fx = Fixture::with_source(growing.clone());
    let db = Database::open(fx.config.clone()).unwrap();
    write(
        &db,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );

    growing.add(
        "0003_replace",
        "DROP TABLE archive;\n--> statement-breakpoint\nALTER TABLE items RENAME TO archive;",
    );
    db.apply_migrations().unwrap();

    assert_eq!(shipped(&db, "archive").len(), 4);
    assert_all_verify(&db, "archive");
}
