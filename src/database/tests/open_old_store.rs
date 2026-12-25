//! An old store catches up with several migrations in one open. Its signing
//! key may be loaded by the bootstrap hook, which runs after them, and a
//! table may meet the rules of synced tables only after the last one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::Value as JsonValue;

use super::super::*;
use super::held_support::GrowingSource;
use super::resend_support::verifies;
use super::sign_upgrade::raw;
use super::{source, Fixture};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::sign::UNSIGNED_MARK_PREFIX;
use crate::crdt::trigger::{CrdtSetupError, UniqueIndexReason};
use crate::db::error::DatabaseError;
use crate::device_id::DatabaseBootstrap;
use crate::error::Result;
use crate::signature::{AuthorId, SignatureProvider, TestSigner, Verdict};
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_RESEND};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const ADD_SLUG: (&str, &str) = (
    "0002_slug",
    "ALTER TABLE items ADD COLUMN slug TEXT DEFAULT 'none';",
);
const FILL_TITLE: (&str, &str) = ("0003_fill", "UPDATE items SET title = upper(title);");

/// A signer whose key only the bootstrap hook loads.
struct KeyFromBootstrap {
    loaded: AtomicBool,
    inner: TestSigner,
}

impl SignatureProvider for KeyFromBootstrap {
    fn sign_column(&self, preimage: &[u8]) -> Result<Vec<u8>> {
        if !self.loaded.load(Ordering::SeqCst) {
            return Err(crate::Error::consumer("the key is not loaded"));
        }
        self.inner.sign_column(preimage)
    }
    fn verify_column(&self, preimage: &[u8], sig: &JsonValue) -> Verdict {
        self.inner.verify_column(preimage, sig)
    }
    fn author_id(&self) -> AuthorId {
        self.inner.author_id()
    }
}

struct LoadKey {
    signer: Arc<KeyFromBootstrap>,
    device: Uuid,
    load: bool,
}

impl DatabaseBootstrap for LoadKey {
    fn bootstrap(&self, _tx: &rusqlite::Transaction<'_>) -> Result<Uuid> {
        self.signer.loaded.store(self.load, Ordering::SeqCst);
        Ok(self.device)
    }
}

/// `fx` with the migrations `entries` and a key the hook loads if `load`.
fn late_key(fx: &Fixture, entries: &[(&str, &str)], load: bool) -> DatabaseConfig {
    let signer = Arc::new(KeyFromBootstrap {
        loaded: AtomicBool::new(false),
        inner: TestSigner::new("vault"),
    });
    DatabaseConfig {
        migration_source: source(entries),
        signature_provider: signer.clone(),
        bootstrap: Arc::new(LoadKey {
            signer,
            device: fx.device,
            load,
        }),
        ..fx.config.clone()
    }
}

/// The closed store of an older version, holding one row.
fn old_store() -> Fixture {
    let fx = Fixture::with_source(source(&[ITEMS]));
    Database::open(fx.config.clone())
        .unwrap()
        .write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('r1', 't')", &[]))
        .unwrap();
    fx
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn unsigned_records(conn: &Connection) -> i64 {
    count(
        conn,
        &format!(
            "SELECT count(*) FROM {TABLE_CRDT_CONFIGS} WHERE key LIKE '{UNSIGNED_MARK_PREFIX}%'"
        ),
    )
}

fn assert_all_signed(db: &Database) {
    let changes = db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    let value = |name: &str| {
        let change = changes.iter().find(|c| c.column_name == name);
        change
            .unwrap_or_else(|| panic!("{name} ships"))
            .value
            .clone()
    };
    assert_eq!(value("slug"), "none");
    assert_eq!(value("title"), "T");
    assert!(changes.iter().all(verifies));
    assert_eq!(
        db.with_locked_conn(|conn| Ok(unsigned_records(conn)))
            .unwrap(),
        0
    );
}

#[test]
fn migrations_of_an_open_are_signed_with_the_key_the_bootstrap_hook_loads() {
    let fx = old_store();

    let db = Database::open(late_key(&fx, &[ITEMS, ADD_SLUG, FILL_TITLE], true))
        .expect("nothing is signed before the hook ran");

    assert_all_signed(&db);
}

#[test]
fn an_open_that_ends_before_it_signed_leaves_the_rest_to_the_next_one() {
    let fx = old_store();
    let migrations = [ITEMS, ADD_SLUG, FILL_TITLE];

    Database::open(late_key(&fx, &migrations, false))
        .err()
        .expect("the values cannot be signed without the key");
    assert_eq!(unsigned_records(&raw(&fx)), 1);
    let db = Database::open(late_key(&fx, &migrations, true)).unwrap();

    assert_all_signed(&db);
}

#[test]
fn signing_an_added_column_after_the_hook_queues_no_resend() {
    let fx = old_store();
    let queued = format!("SELECT count(*) FROM {TABLE_RESEND}");
    let before = count(&raw(&fx), &queued);

    drop(Database::open(late_key(&fx, &[ITEMS, ADD_SLUG], true)).unwrap());

    assert_eq!(count(&raw(&fx), &queued), before);
}

const TAGS: (&str, &str) = (
    "0001_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);",
);
/// Rebuilds `tags` with an inline UNIQUE, which no store can resolve.
const INLINE_UNIQUE: (&str, &str) = (
    "0002_inline",
    "CREATE TABLE tags_new (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL UNIQUE);\n\
     --> statement-breakpoint\n\
     DROP TABLE tags;\n--> statement-breakpoint\n\
     ALTER TABLE tags_new RENAME TO tags;",
);
const MERGE_INDEX: (&str, &str) = (
    "0003_merge",
    "CREATE TABLE tags_new (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);\n\
     --> statement-breakpoint\n\
     DROP TABLE tags;\n--> statement-breakpoint\n\
     ALTER TABLE tags_new RENAME TO tags;\n--> statement-breakpoint\n\
     CREATE UNIQUE INDEX tags_merge ON tags (name);",
);

#[test]
fn a_later_migration_may_repair_a_renamed_table() {
    for start in [&[][..], &[TAGS][..]] {
        let mut fx = Fixture::with_source(source(start));
        drop(Database::open(fx.config.clone()).unwrap());
        fx.config.migration_source = source(&[TAGS, INLINE_UNIQUE, MERGE_INDEX]);

        Database::open(fx.config.clone()).expect("the last migration meets the rules");
    }
}

#[test]
fn the_last_migration_of_an_open_does_not_commit_a_table_that_breaks_the_rules() {
    let mut fx = Fixture::with_source(source(&[TAGS]));
    drop(Database::open(fx.config.clone()).unwrap());
    fx.config.migration_source = source(&[TAGS, INLINE_UNIQUE]);

    let err = Database::open(fx.config.clone()).err().expect("refused");

    assert!(
        matches!(
            err,
            crate::Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::UniqueIndexUnresolvable {
                    reason: UniqueIndexReason::NotNullWithoutMerge,
                    ..
                }
            ))
        ),
        "{err:?}"
    );
    fx.config.migration_source = source(&[TAGS]);
    Database::open(fx.config.clone()).expect("the refused migration left nothing behind");
}

#[test]
fn a_column_is_added_to_a_table_a_later_migration_repairs() {
    const PARTIAL: &str = "CREATE UNIQUE INDEX items_title ON items (title) WHERE title <> '';";
    const REPAIR: (&str, &str) = ("0003_repair", "DROP INDEX items_title;");
    let mut fx = old_store();
    // An older version accepted a partial index.
    raw(&fx).execute_batch(PARTIAL).unwrap();
    fx.config.migration_source = source(&[ITEMS, ADD_SLUG, REPAIR]);

    let db = Database::open(fx.config.clone()).expect("the last migration meets the rules");

    db.write(|tx| tx.execute("UPDATE items SET slug = 's' WHERE id = 'r1'", &[]))
        .unwrap();
    let changes = db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    let slug = changes.iter().find(|c| c.column_name == "slug").unwrap();
    assert_eq!(slug.value, "s");
    assert!(verifies(slug));
}

#[test]
fn a_value_that_was_unsigned_before_the_migration_stays_unsigned() {
    let fx = old_store();
    // An apply policy may keep a value without its signature.
    raw(&fx)
        .execute_batch(&format!(
            "UPDATE {TABLE_CRDT_CONFIGS} SET value = '0' WHERE key = 'triggers_enabled';\
             UPDATE items SET {COLUMN_SIGS_COLUMN} = '{{}}';\
             UPDATE {TABLE_CRDT_CONFIGS} SET value = '1' WHERE key = 'triggers_enabled';"
        ))
        .unwrap();

    let db = Database::open(late_key(&fx, &[ITEMS, ADD_SLUG], true)).unwrap();

    let signed: String = db
        .with_locked_conn(|conn| {
            Ok(conn
                .query_row(
                    &format!(
                        "SELECT group_concat(key) FROM items, json_each({COLUMN_SIGS_COLUMN}) \
                         WHERE length(value) > 0"
                    ),
                    [],
                    |r| r.get(0),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(signed, "slug");
}

#[test]
fn a_scan_refuses_a_value_whose_signature_is_still_to_come() {
    let fx = old_store();
    let migrations = [ITEMS, FILL_TITLE];
    Database::open(late_key(&fx, &migrations, false))
        .err()
        .expect("the values cannot be signed without the key");

    let device = fx.device.to_string();
    let err = crate::crdt::scanner::scan_table_for_local_changes(
        &raw(&fx),
        "items",
        None,
        &device,
        ScanFilters::default(),
    )
    .unwrap_err();

    assert!(
        matches!(err, DatabaseError::UnsignedColumn { .. }),
        "{err:?}"
    );
}

#[test]
fn a_migration_of_an_open_that_writes_an_unsignable_value_is_rolled_back() {
    const REAL: (&str, &str) = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, size REAL);",
    );
    const INFINITE: (&str, &str) = ("0002_infinite", "UPDATE items SET size = 9e999;");
    let mut fx = Fixture::with_source(source(&[REAL]));
    Database::open(fx.config.clone())
        .unwrap()
        .write(|tx| tx.execute("INSERT INTO items (id, size) VALUES ('r1', 1.5)", &[]))
        .unwrap();
    fx.config.migration_source = source(&[REAL, INFINITE]);

    Database::open(fx.config.clone())
        .err()
        .expect("no signature covers an infinite value");

    fx.config.migration_source = source(&[REAL]);
    let db = Database::open(fx.config.clone()).expect("the migration left nothing behind");
    let changes = db
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    assert_eq!(
        changes
            .iter()
            .find(|c| c.column_name == "size")
            .unwrap()
            .value,
        1.5
    );
}

#[test]
fn an_open_store_commits_no_migration_that_breaks_the_rules_for_a_later_one_to_repair() {
    let growing = GrowingSource::with(&[TAGS]);
    let fx = Fixture::with_source(growing.clone());
    let db = Database::open(fx.config.clone()).unwrap();
    growing.add(INLINE_UNIQUE.0, INLINE_UNIQUE.1);
    growing.add("0003_broken", "INSERT INTO missing VALUES (1);");

    db.apply_migrations().expect_err("refused");

    let sql = "SELECT count(*) FROM sqlite_master WHERE name = 'tags' AND sql LIKE '%UNIQUE%'";
    assert_eq!(db.with_locked_conn(|conn| Ok(count(conn, sql))).unwrap(), 0);
}

#[test]
fn a_value_written_while_its_table_had_another_name_is_signed() {
    const AWAY: (&str, &str) = ("0004_away", "ALTER TABLE items RENAME TO parked;");
    const FILL: (&str, &str) = ("0005_fill", "UPDATE parked SET title = upper(title);");
    const BACK: (&str, &str) = ("0006_back", "ALTER TABLE parked RENAME TO items;");
    let fx = old_store();
    // Its own open: the fill is then the only thing left unsigned.
    drop(Database::open(late_key(&fx, &[ITEMS, ADD_SLUG], true)).unwrap());

    let db = Database::open(late_key(&fx, &[ITEMS, ADD_SLUG, AWAY, FILL, BACK], true)).unwrap();

    assert_all_signed(&db);
}

#[test]
fn a_retried_open_checks_the_tables_an_earlier_one_left() {
    const BROKEN: (&str, &str) = ("0003_broken", "INSERT INTO missing VALUES (1);");
    const HARMLESS: (&str, &str) = ("0003_harmless", "CREATE INDEX tags_name ON tags (name);");
    let mut fx = Fixture::with_source(source(&[TAGS]));
    drop(Database::open(fx.config.clone()).unwrap());
    fx.config.migration_source = source(&[TAGS, INLINE_UNIQUE, BROKEN]);
    Database::open(fx.config.clone()).err().expect("broken");

    fx.config.migration_source = source(&[TAGS, INLINE_UNIQUE, HARMLESS]);
    Database::open(fx.config.clone()).err().expect("refused");

    fx.config.migration_source = source(&[TAGS, INLINE_UNIQUE, MERGE_INDEX]);
    Database::open(fx.config.clone()).expect("the last migration was not committed");
}

#[test]
fn a_rebuilt_table_with_an_unsignable_value_is_rolled_back() {
    const REAL: (&str, &str) = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, size REAL);",
    );
    let rebuild = format!(
        "CREATE TABLE items_new (id TEXT PRIMARY KEY NOT NULL, size REAL);\n\
         --> statement-breakpoint\n\
         INSERT INTO items_new (id, size, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}, \
         {COLUMN_SIGS_COLUMN}) SELECT id, 9e999, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}, \
         {COLUMN_SIGS_COLUMN} FROM items;\n--> statement-breakpoint\n\
         DROP TABLE items;\n--> statement-breakpoint\n\
         ALTER TABLE items_new RENAME TO items;"
    );
    let mut fx = Fixture::with_source(source(&[REAL]));
    Database::open(fx.config.clone())
        .unwrap()
        .write(|tx| tx.execute("INSERT INTO items (id, size) VALUES ('r1', 1.5)", &[]))
        .unwrap();
    fx.config.migration_source = source(&[REAL, ("0002_rebuild", &rebuild)]);

    Database::open(fx.config.clone())
        .err()
        .expect("no signature covers an infinite value");

    fx.config.migration_source = source(&[REAL]);
    Database::open(fx.config.clone()).expect("the migration left nothing behind");
}

/// A hook that repairs what breaks the rules of synced tables.
struct DropIndex(Uuid);

impl DatabaseBootstrap for DropIndex {
    fn bootstrap(&self, tx: &rusqlite::Transaction<'_>) -> Result<Uuid> {
        tx.execute_batch("DROP INDEX IF EXISTS items_title;")
            .map_err(DatabaseError::from)?;
        Ok(self.0)
    }
}

#[test]
fn the_bootstrap_hook_may_repair_a_table_no_migration_changed() {
    let mut fx = old_store();
    raw(&fx)
        .execute_batch("CREATE UNIQUE INDEX items_title ON items (title) WHERE title <> '';")
        .unwrap();
    fx.config.migration_source = source(&[ITEMS, ("0002_other", TAGS.1)]);
    fx.config.bootstrap = Arc::new(DropIndex(fx.device));

    Database::open(fx.config.clone()).expect("the hook repairs the table");
}
