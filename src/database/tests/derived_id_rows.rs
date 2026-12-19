//! Derived ids in a store (spec 005): a migration re-keys a table with
//! existing rows to a derived id, and stores that create the same natural
//! key concurrently land on one row. The natural key is a merge index
//! (`_merge`): setup refuses a `UNIQUE` index of `NOT NULL` columns under any
//! other name, and rows under one derived id never collide on it.

use rusqlite::types::Value;
use serde_json::{Map, Value as JsonValue};
use uuid::Uuid;

use super::super::*;
use super::resend_support::verifies;
use super::unique_conflict::{apply, exchange, nothing_held, write};
use super::{source, Fixture};
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::ScanFilters;
use crate::derived_id;

const NS: &str = "8f0b6d3c-2a51-4e0e-9a43-6a1f0f6c2b10";

const PREFS: (&str, &str) = (
    "0001_prefs",
    "CREATE TABLE prefs (name TEXT PRIMARY KEY NOT NULL, value TEXT);",
);

/// Rebuilds `prefs` with a derived `id` in place of its natural key, the
/// rows keeping their values and HLCs.
fn rekey() -> (&'static str, String) {
    (
        "0002_prefs_id",
        format!(
            "CREATE TABLE prefs_new (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL, value TEXT);
--> statement-breakpoint
             CREATE UNIQUE INDEX prefs_name_merge ON prefs_new (name);
--> statement-breakpoint
             INSERT INTO prefs_new (id, name, value, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN})
               SELECT crdt_derived_id('{NS}', name), name, value, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN}
               FROM prefs;
--> statement-breakpoint
             DROP TABLE prefs;
--> statement-breakpoint
             ALTER TABLE prefs_new RENAME TO prefs;"
        ),
    )
}

/// [`rekey`], copying the signatures made for the old key as well.
fn rekey_with_old_signatures() -> (&'static str, String) {
    let (name, sql) = rekey();
    let sql = sql
        .replace(
            &format!("{COLUMN_HLCS_COLUMN})\n"),
            &format!("{COLUMN_HLCS_COLUMN}, {COLUMN_SIGS_COLUMN})\n"),
        )
        .replace(
            &format!("{COLUMN_HLCS_COLUMN}\n"),
            &format!("{COLUMN_HLCS_COLUMN}, {COLUMN_SIGS_COLUMN}\n"),
        );
    assert!(sql.contains(COLUMN_SIGS_COLUMN), "{sql}");
    (name, sql)
}

fn ids_and_hlcs(db: &Database) -> Vec<(String, String, String)> {
    db.read(|ro| {
        ro.query_map(
            &format!("SELECT id, name, {COLUMN_HLCS_COLUMN} FROM prefs ORDER BY name"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(Error::from)
    })
    .unwrap()
}

fn hlcs(db: &Database) -> Vec<(String, String)> {
    db.read(|ro| {
        ro.query_map(
            &format!("SELECT name, {COLUMN_HLCS_COLUMN} FROM prefs ORDER BY name"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(Error::from)
    })
    .unwrap()
}

/// A closed store whose `prefs` holds `theme` and `lang`.
fn store_with_prefs() -> Fixture {
    let fx = Fixture::with_source(source(&[PREFS]));
    let db = Database::open(fx.config.clone()).unwrap();
    write(
        &db,
        "INSERT INTO prefs (name, value) VALUES ('theme', 'dark'), ('lang', 'de')",
    );
    fx
}

fn rekeyed(mut fx: Fixture) -> (Fixture, Database) {
    let (name, sql) = rekey();
    fx.config.migration_source = source(&[PREFS, (name, sql.as_str())]);
    let db = Database::open(fx.config.clone()).unwrap();
    (fx, db)
}

#[test]
fn a_migration_gives_existing_rows_their_derived_id_and_keeps_their_hlcs() {
    let fx = store_with_prefs();
    let before = {
        let db = Database::open(fx.config.clone()).unwrap();
        hlcs(&db)
    };

    let (_fx, db) = rekeyed(fx);

    let namespace = Uuid::parse_str(NS).unwrap();
    let rows = ids_and_hlcs(&db);
    for (id, name, _) in &rows {
        let expected = derived_id(&namespace, &[Value::Text(name.clone())]).unwrap();
        assert_eq!(id, &expected.to_string(), "{name}");
    }
    for ((name, old), (_, new)) in before.iter().zip(hlcs(&db)) {
        let (old, new): (Map<String, JsonValue>, Map<String, JsonValue>) = (
            serde_json::from_str(old).unwrap(),
            serde_json::from_str(&new).unwrap(),
        );
        for (column, hlc) in &old {
            assert_eq!(new.get(column), Some(hlc), "{name}: {column} keeps its HLC");
        }
        assert!(
            new.get("name").is_some_and(JsonValue::is_string),
            "{name}: the former key column has an HLC now: {new:?}"
        );
    }
}

#[test]
fn the_values_of_a_table_a_migration_rebuilt_verify() {
    let (_fx, db) = rekeyed(store_with_prefs());

    let shipped = db
        .scan_table_for_local_changes("prefs", None, ScanFilters::default())
        .unwrap();
    assert!(!shipped.is_empty());
    assert!(shipped.iter().all(verifies), "{shipped:?}");
}

#[test]
fn signatures_a_rebuild_copied_from_the_old_key_are_made_again() {
    let mut fx = store_with_prefs();
    let (name, sql) = rekey_with_old_signatures();
    fx.config.migration_source = source(&[PREFS, (name, sql.as_str())]);
    let db = Database::open(fx.config.clone()).unwrap();

    let shipped = db
        .scan_table_for_local_changes("prefs", None, ScanFilters::default())
        .unwrap();
    assert!(!shipped.is_empty());
    assert!(shipped.iter().all(verifies), "{shipped:?}");
}

#[test]
fn two_stores_that_run_the_migration_give_a_row_the_same_id() {
    let (_a, a) = rekeyed(store_with_prefs());
    let (_b, b) = rekeyed(store_with_prefs());

    let ids = |db: &Database| -> Vec<(String, String)> {
        ids_and_hlcs(db)
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect()
    };
    assert_eq!(ids(&a), ids(&b));
}

#[test]
fn an_empty_store_receives_the_rows_of_a_rebuilt_table_whole() {
    let (_a, a) = rekeyed(store_with_prefs());
    let (name, sql) = rekey();
    let empty = Database::open(Fixture::with_source(source(&[PREFS, (name, sql.as_str())])).config)
        .unwrap();

    let shipped = a
        .scan_table_for_local_changes("prefs", None, ScanFilters::default())
        .unwrap();
    assert!(
        shipped.iter().any(|c| c.column_name == "name"),
        "the former key column ships: {shipped:?}"
    );
    apply(&empty, shipped);

    let names = |db: &Database| -> Vec<(String, String)> {
        ids_and_hlcs(db)
            .into_iter()
            .map(|(id, name, _)| (id, name))
            .collect()
    };
    assert_eq!(names(&empty), names(&a));
    nothing_held(&[&empty]);
}

const SETTINGS: (&str, &str) = (
    "0001_settings",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, device TEXT NOT NULL, \
     name TEXT NOT NULL, value TEXT);
--> statement-breakpoint
     CREATE UNIQUE INDEX items_device_name_merge ON items (device, name);",
);

fn set(db: &Database, value: &str) {
    write(
        db,
        &format!(
            "INSERT INTO items (id, device, name, value) \
             VALUES (crdt_derived_id('{NS}', 'vault', 'theme'), 'vault', 'theme', '{value}') \
             ON CONFLICT (id) DO UPDATE SET value = excluded.value"
        ),
    );
}

fn settings(db: &Database) -> Vec<(String, String)> {
    db.read(|ro| {
        ro.query_map("SELECT name, value FROM items", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(Error::from)
    })
    .unwrap()
}

#[test]
fn stores_that_create_the_same_natural_key_concurrently_converge() {
    let open = || Database::open(Fixture::with_source(source(&[SETTINGS])).config).unwrap();
    let (a, b) = (open(), open());
    set(&a, "dark");
    set(&b, "light");

    exchange(&a, &b);

    assert_eq!(settings(&a).len(), 1);
    assert_eq!(settings(&a), settings(&b));
    nothing_held(&[&a, &b]);
}
