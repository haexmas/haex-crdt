//! A column dropped from a synced table takes its records with it: the drop
//! runs in a consumer migration, and a column added again under the name
//! starts without the old HLC and signature.

use super::super::*;
use super::held_support::GrowingSource;
use super::renamed_columns::{hlcs, schema, shipped};
use super::resend_support::{verifies, write};
use super::{source, Fixture};
use crate::crdt::columns::DELETED_ROWS_TABLE;
use crate::table_names::TABLE_RESEND;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, extra TEXT);",
);
const DROP_EXTRA: (&str, &str) = ("0002_drop", "ALTER TABLE items DROP COLUMN extra;");
const INSERT: &str = "INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')";

#[test]
fn a_migration_applied_on_open_can_drop_a_synced_column() {
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    write(&Database::open(fx.config.clone()).unwrap(), INSERT);
    fx.config.migration_source = source(&[ITEMS, DROP_EXTRA]);
    Database::open(fx.config.clone()).expect("the store opens after the column is dropped");
}

#[test]
fn apply_migrations_can_drop_a_synced_column() {
    let growing = GrowingSource::with(&[ITEMS]);
    let db = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
    write(&db, INSERT);
    growing.add(DROP_EXTRA.0, DROP_EXTRA.1);
    db.apply_migrations().expect("the column is dropped");
}

#[test]
fn a_column_added_again_under_a_dropped_name_ships_verifiable_values() {
    let a = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    write(&a, INSERT);
    schema(
        &a,
        &[
            "ALTER TABLE items DROP COLUMN extra",
            "ALTER TABLE items ADD COLUMN extra TEXT DEFAULT 'n'",
        ],
    )
    .unwrap();
    let changes = shipped(&a, "items");
    for change in &changes {
        assert!(
            verifies(change),
            "`{}` = {} under {} does not verify",
            change.column_name,
            change.value,
            change.hlc_timestamp
        );
    }
    let b = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    let outcome = b.apply_remote_changes(changes).unwrap();
    assert!(
        outcome.groups.refused.is_empty(),
        "{:?}",
        outcome.groups.refused
    );
}

const WIDE: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, extra TEXT, \
     \"Old-Note\" TEXT);",
);
const INSERT_WIDE: &str =
    "INSERT INTO items (id, body, extra, \"Old-Note\") VALUES ('a', 'b', 'x', 'n')";

/// Opens a store on [`WIDE`] with a row, then runs `migration`, through a
/// reopen or through `apply_migrations`.
fn migrated(migration: &str, reopen: bool) -> (Database, Fixture) {
    let growing = GrowingSource::with(&[WIDE]);
    let fx = Fixture::with_source(growing.clone());
    let db = Database::open(fx.config.clone()).unwrap();
    write(&db, INSERT_WIDE);
    growing.add("0002_change", migration);
    if reopen {
        drop(db);
        (Database::open(fx.config.clone()).unwrap(), fx)
    } else {
        db.apply_migrations().unwrap();
        (db, fx)
    }
}

/// The columns row `a` of `table` has records for; every shipped one must
/// verify.
fn recorded(db: &Database, table: &str) -> Vec<String> {
    for change in shipped(db, table) {
        assert!(
            verifies(&change),
            "{table}.{} = {}",
            change.column_name,
            change.value
        );
    }
    let mut columns: Vec<String> = hlcs(db, table, "a")
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    columns.sort();
    columns
}

#[test]
fn a_migration_keeps_the_records_of_exactly_the_columns_left() {
    let cases: [(&str, &str, &[&str]); 6] = [
        (
            "ALTER TABLE items DROP COLUMN EXTRA;\n--> statement-breakpoint\n\
             ALTER TABLE items DROP \"old-note\";",
            "items",
            &["body"],
        ),
        (
            "ALTER TABLE items DROP COLUMN extra;\n--> statement-breakpoint\n\
             ALTER TABLE items ADD COLUMN extra TEXT DEFAULT 'd';\n--> statement-breakpoint\n\
             UPDATE items SET extra = 'filled';",
            "items",
            &["Old-Note", "body", "extra"],
        ),
        (
            "ALTER TABLE items DROP COLUMN extra;\n--> statement-breakpoint\n\
             ALTER TABLE items RENAME COLUMN body TO extra;",
            "items",
            &["Old-Note", "extra"],
        ),
        (
            "ALTER TABLE items RENAME COLUMN body TO text;\n--> statement-breakpoint\n\
             ALTER TABLE items DROP COLUMN text;\n--> statement-breakpoint\n\
             ALTER TABLE items ADD COLUMN text TEXT DEFAULT 'd';",
            "items",
            &["Old-Note", "extra", "text"],
        ),
        (
            "ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
             ALTER TABLE things DROP COLUMN extra;\n--> statement-breakpoint\n\
             UPDATE things SET body = 'later';\n--> statement-breakpoint\n\
             ALTER TABLE things DROP COLUMN \"Old-Note\";",
            "things",
            &["body"],
        ),
        (
            "UPDATE items SET extra = 'gone';\n--> statement-breakpoint\n\
             ALTER TABLE items DROP COLUMN extra;",
            "items",
            &["Old-Note", "body"],
        ),
    ];
    // Both paths share the statements, so each case takes one; the renamed
    // table differs at the end of a migration and takes both.
    for (i, (migration, table, columns)) in cases.into_iter().enumerate() {
        let paths: &[bool] = if table == "things" {
            &[true, false]
        } else if i % 2 == 0 {
            &[true]
        } else {
            &[false]
        };
        for &reopen in paths {
            let (db, _fx) = migrated(migration, reopen);
            assert_eq!(recorded(&db, table), columns, "{reopen}: {migration}");
            let triggers: i64 = db
                .with_locked_conn(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*) FROM sqlite_master \
                         WHERE type = 'trigger' AND tbl_name = ?1",
                        [table],
                        |r| r.get(0),
                    )
                    .map_err(crate::Error::from)
                })
                .unwrap();
            assert_eq!(triggers, 3, "{reopen}: {migration}");
        }
    }
}

#[test]
fn a_schema_write_can_drop_a_column_it_has_just_written() {
    let a = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    write(&a, INSERT);
    schema(
        &a,
        &[
            "UPDATE items SET extra = 'gone' WHERE id = 'a'",
            "ALTER TABLE items DROP COLUMN Extra",
        ],
    )
    .unwrap();
    assert_eq!(recorded(&a, "items"), ["body"]);
}

#[test]
fn a_dropped_column_takes_its_queued_resends_with_it() {
    let a = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    write(&a, INSERT);
    let queued = |db: &Database| -> Vec<String> {
        db.with_locked_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT column_name FROM {TABLE_RESEND} ORDER BY column_name"
            ))?;
            let names = stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(names)
        })
        .unwrap()
    };
    a.with_locked_conn(|conn| {
        for column in ["body", "extra"] {
            conn.execute(
                &format!(
                    "INSERT INTO {TABLE_RESEND} (table_name, row_pks, column_name, delivered_at) \
                     VALUES ('items', '{{\"id\":\"a\"}}', ?1, '1/1')"
                ),
                [column],
            )?;
        }
        Ok(())
    })
    .unwrap();

    schema(&a, &["ALTER TABLE items DROP COLUMN extra"]).unwrap();

    assert_eq!(queued(&a), ["body"]);
}

const TAGS: (&str, &str) = (
    "0001_tags",
    "CREATE TABLE tags (item TEXT NOT NULL, tag TEXT NOT NULL, note TEXT, \
     PRIMARY KEY (item, tag));",
);

#[test]
fn a_migration_can_replace_the_only_data_column_of_a_composite_key() {
    const REPLACE: (&str, &str) = (
        "0002_replace",
        "ALTER TABLE tags DROP COLUMN note;\n--> statement-breakpoint\n\
         ALTER TABLE tags ADD COLUMN label TEXT;",
    );
    let tag = "INSERT INTO tags (item, tag, note) VALUES ('i', 't', 'n')";
    let mut fx = Fixture::with_source(source(&[TAGS]));
    write(&Database::open(fx.config.clone()).unwrap(), tag);
    fx.config.migration_source = source(&[TAGS, REPLACE]);
    let reopened = Database::open(fx.config.clone()).expect("the store opens");

    let growing = GrowingSource::with(&[TAGS]);
    let migrated = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
    write(&migrated, tag);
    growing.add(REPLACE.0, REPLACE.1);
    migrated.apply_migrations().expect("the column is replaced");

    for db in [reopened, migrated] {
        write(&db, "UPDATE tags SET label = 'l'");
        let changes = shipped(&db, "tags");
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].value, "l");
        assert!(verifies(&changes[0]));
    }
}

/// Opens a store with a tag, adds `migration` and opens it again.
fn reopened_with_tag(migration: &'static str) -> (Fixture, crate::Result<Database>) {
    let mut fx = Fixture::with_source(source(&[TAGS]));
    write(
        &Database::open(fx.config.clone()).unwrap(),
        "INSERT INTO tags (item, tag, note) VALUES ('i', 't', 'n')",
    );
    fx.config.migration_source = source(&[TAGS, ("0002_change", migration)]);
    let reopened = Database::open(fx.config.clone());
    (fx, reopened)
}

#[test]
fn the_new_data_column_may_come_after_other_changes_of_the_table() {
    let (_fx, db) = reopened_with_tag(
        "ALTER TABLE tags DROP COLUMN note;\n--> statement-breakpoint\n\
         ALTER TABLE tags RENAME COLUMN item TO thing;\n--> statement-breakpoint\n\
         ALTER TABLE tags RENAME TO labels;\n--> statement-breakpoint\n\
         ALTER TABLE labels ADD COLUMN label TEXT;",
    );
    let db = db.expect("the store opens");
    write(&db, "UPDATE labels SET label = 'l'");
    // A renamed table is also queued for resend as a whole.
    let changes = shipped(&db, "labels");
    assert!(!changes.is_empty());
    for change in &changes {
        assert_eq!(change.value, "l");
        assert!(verifies(change));
    }
}

#[test]
fn a_data_column_made_local_can_be_replaced_in_the_same_migration() {
    let (_fx, db) = reopened_with_tag(
        "ALTER TABLE tags RENAME COLUMN note TO note_no_sync;\n--> statement-breakpoint\n\
         ALTER TABLE tags ADD COLUMN label TEXT;",
    );
    let db = db.expect("the store opens");
    write(&db, "UPDATE tags SET label = 'l', note_no_sync = 'm'");
    let changes = shipped(&db, "tags");
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].value, "l");
    assert!(verifies(&changes[0]));
}

#[test]
fn a_dropped_table_needs_no_data_column() {
    let (_fx, db) = reopened_with_tag(
        "ALTER TABLE tags DROP COLUMN note;\n--> statement-breakpoint\nDROP TABLE tags;",
    );
    db.expect("the store opens");
}

/// The second table takes over the first one's name, and with it the name of
/// its delete trigger.
#[test]
fn a_name_swap_does_not_hide_a_table_left_without_data() {
    const PAIR: (&str, &str) = (
        "0001_pair",
        "CREATE TABLE items (a TEXT NOT NULL, b TEXT NOT NULL, v TEXT, PRIMARY KEY (a, b));\n\
         --> statement-breakpoint\n\
         CREATE TABLE other (id TEXT PRIMARY KEY NOT NULL, x TEXT, y TEXT);",
    );
    const SWAP: (&str, &str) = (
        "0002_swap",
        "ALTER TABLE items RENAME TO kept;\n--> statement-breakpoint\n\
         ALTER TABLE kept DROP COLUMN v;\n--> statement-breakpoint\n\
         ALTER TABLE other RENAME TO items;\n--> statement-breakpoint\n\
         ALTER TABLE items DROP COLUMN x;",
    );
    let mut fx = Fixture::with_source(source(&[PAIR]));
    Database::open(fx.config.clone()).unwrap();
    fx.config.migration_source = source(&[PAIR, SWAP]);
    assert!(Database::open(fx.config.clone()).is_err());
    fx.config.migration_source = source(&[PAIR]);
    Database::open(fx.config.clone()).expect("the store opens as it was");
}

#[test]
fn a_rename_does_not_hide_a_table_left_without_data() {
    let (mut fx, db) = reopened_with_tag(
        "ALTER TABLE tags DROP COLUMN note;\n--> statement-breakpoint\n\
         ALTER TABLE tags RENAME TO labels;",
    );
    assert!(db.is_err());
    // The migration was undone: the store still opens as it was.
    fx.config.migration_source = source(&[TAGS]);
    let db = Database::open(fx.config.clone()).expect("the store opens");
    assert_eq!(shipped(&db, "tags").len(), 1);
}

#[test]
fn a_migration_that_leaves_a_composite_key_without_data_is_undone() {
    let growing = GrowingSource::with(&[TAGS]);
    let db = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
    write(
        &db,
        "INSERT INTO tags (item, tag, note) VALUES ('i', 't', 'n')",
    );
    growing.add("0002_drop", "ALTER TABLE tags DROP COLUMN note;");
    let error = db.apply_migrations().unwrap_err().to_string();
    assert!(error.contains("tags"), "{error}");
    assert_eq!(shipped(&db, "tags").len(), 1);
}

/// A column added in the migration that renames its table is new all the
/// same, also under a name the migration freed before or after the rename.
#[test]
fn a_column_added_in_the_migration_that_renames_its_table_ships() {
    for migration in [
        "ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
         ALTER TABLE things DROP COLUMN extra;\n--> statement-breakpoint\n\
         ALTER TABLE things ADD COLUMN extra TEXT DEFAULT 'draft';\n--> statement-breakpoint\n\
         UPDATE things SET extra = 'filled';",
        "ALTER TABLE items DROP COLUMN extra;\n--> statement-breakpoint\n\
         ALTER TABLE items RENAME TO things;\n--> statement-breakpoint\n\
         ALTER TABLE things ADD COLUMN extra TEXT DEFAULT 'draft';\n--> statement-breakpoint\n\
         UPDATE things SET extra = 'filled';",
    ] {
        let mut fx = Fixture::with_source(source(&[ITEMS]));
        write(&Database::open(fx.config.clone()).unwrap(), INSERT);
        fx.config.migration_source = source(&[ITEMS, ("0002_change", migration)]);
        let reopened = Database::open(fx.config.clone()).unwrap();

        let growing = GrowingSource::with(&[ITEMS]);
        let migrated = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
        write(&migrated, INSERT);
        growing.add("0002_change", migration);
        migrated.apply_migrations().unwrap();

        for (path, db) in [("open", reopened), ("apply_migrations", migrated)] {
            let extra: Vec<_> = shipped(&db, "things")
                .into_iter()
                .filter(|change| change.column_name == "extra")
                .collect();
            assert!(!extra.is_empty(), "{path}: {migration}");
            for change in &extra {
                assert_eq!(change.value, "filled", "{path}");
                assert_eq!(
                    change.hlc_timestamp, "0/1",
                    "{path}: no write of this store"
                );
                assert!(verifies(change), "{path}");
            }
        }
    }
}

#[test]
fn dropping_a_column_after_a_name_swap_leaves_the_other_tables_triggers() {
    const THINGS: (&str, &str) = (
        "0002_things",
        "CREATE TABLE things (id TEXT PRIMARY KEY NOT NULL, body TEXT, extra TEXT);",
    );
    const SWAP: (&str, &str) = (
        "0003_swap",
        "ALTER TABLE items RENAME TO other;\n--> statement-breakpoint\n\
         ALTER TABLE things RENAME TO items;\n--> statement-breakpoint\n\
         ALTER TABLE other RENAME TO things;\n--> statement-breakpoint\n\
         ALTER TABLE things DROP COLUMN extra;\n--> statement-breakpoint\n\
         DELETE FROM items;",
    );
    let mut fx = Fixture::with_source(source(&[ITEMS, THINGS]));
    let db = Database::open(fx.config.clone()).unwrap();
    write(&db, INSERT);
    write(&db, "INSERT INTO things (id, body) VALUES ('t', 'b')");
    drop(db);
    fx.config.migration_source = source(&[ITEMS, THINGS, SWAP]);
    let db = Database::open(fx.config.clone()).unwrap();

    let deletes: i64 = db
        .with_locked_conn(|conn| {
            Ok(conn.query_row(
                &format!("SELECT COUNT(*) FROM {}", DELETED_ROWS_TABLE),
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(deletes, 1);
    // Both tables work under their new names.
    write(&db, "UPDATE things SET body = 'new'");
    write(&db, "INSERT INTO items (id, body) VALUES ('n', 'b')");
    for table in ["items", "things"] {
        let changes = shipped(&db, table);
        assert!(!changes.is_empty(), "{table}");
        assert!(changes.iter().all(verifies), "{table}");
    }
}
