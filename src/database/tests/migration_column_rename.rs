//! A consumer migration that renames a column of a synced table (spec 007):
//! applied on open or through `apply_migrations`, every value moves to the
//! new name with its HLC and a signature over the new name, and the renamed
//! column gets no baseline.

use serde_json::Value as JsonValue;

use super::super::*;
use super::held_support::GrowingSource;
use super::renamed_columns::{hlcs, of_column, shipped};
use super::resend_support::{verifies, write};
use super::{source, Fixture};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, tag TEXT);",
);
const RENAME: (&str, &str) = (
    "0002_label",
    "ALTER TABLE items RENAME COLUMN tag TO label;",
);
const WRITE_THEN_RENAME: (&str, &str) = (
    "0002_label",
    "UPDATE items SET tag = 'fresh';\n--> statement-breakpoint\n\
     ALTER TABLE items RENAME COLUMN tag TO label;",
);

fn insert_two(db: &Database) {
    write(
        db,
        "INSERT INTO items (id, body, tag) VALUES ('a', 'b', 'x'), ('c', 'd', 'y')",
    );
}

/// Every value of `items` is under `label` with the HLC `tag` had in
/// `before`, nothing is under `tag`, and every change verifies.
fn assert_moved(db: &Database, before: &[(&str, JsonValue)]) {
    for (id, hlc) in before {
        let map = hlcs(db, "items", id);
        assert_eq!(&map["label"], hlc, "row {id} keeps its HLC");
        assert_ne!(map["label"], JsonValue::from("0/1"), "no baseline");
        assert!(map.get("tag").is_none());
    }
    let changes = shipped(db, "items");
    assert!(of_column(&changes, "tag").is_empty());
    assert_eq!(of_column(&changes, "label").len(), before.len());
    assert!(changes.iter().all(verifies));
}

fn tag_hlcs(db: &Database) -> Vec<(&'static str, JsonValue)> {
    ["a", "c"]
        .into_iter()
        .map(|id| (id, hlcs(db, "items", id)["tag"].clone()))
        .collect()
}

#[test]
fn a_column_a_migration_renamed_on_open_keeps_its_values_in_sync() {
    let mut fx = Fixture::with_source(source(&[ITEMS]));
    let before = {
        let db = Database::open(fx.config.clone()).unwrap();
        insert_two(&db);
        tag_hlcs(&db)
    };
    fx.config.migration_source = source(&[ITEMS, RENAME]);
    let db = Database::open(fx.config.clone()).unwrap();
    assert_moved(&db, &before);
}

#[test]
fn a_column_apply_migrations_renamed_keeps_its_values_in_sync() {
    let growing = GrowingSource::with(&[ITEMS]);
    let db = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
    insert_two(&db);
    let before = tag_hlcs(&db);
    growing.add(RENAME.0, RENAME.1);
    db.apply_migrations().unwrap();
    assert_moved(&db, &before);

    write(&db, "UPDATE items SET label = 'later' WHERE id = 'a'");
    let changes = shipped(&db, "items");
    assert!(of_column(&changes, "tag").is_empty());
    assert!(changes.iter().all(verifies));
}

#[test]
fn a_column_written_before_its_rename_in_one_migration_is_signed_under_the_new_name() {
    // `apply_migrations` signs at the migration's commit, open in the triggers.
    let growing = GrowingSource::with(&[ITEMS]);
    let db = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
    insert_two(&db);
    growing.add(WRITE_THEN_RENAME.0, WRITE_THEN_RENAME.1);
    db.apply_migrations().unwrap();
    let changes = shipped(&db, "items");
    let labels = of_column(&changes, "label");
    assert_eq!(labels.len(), 2);
    assert!(labels.iter().all(|c| c.value == "fresh"));
    assert!(changes.iter().all(verifies));

    let mut fx = Fixture::with_source(source(&[ITEMS]));
    insert_two(&Database::open(fx.config.clone()).unwrap());
    fx.config.migration_source = source(&[ITEMS, WRITE_THEN_RENAME]);
    let db = Database::open(fx.config.clone()).unwrap();
    let changes = shipped(&db, "items");
    assert_eq!(of_column(&changes, "label").len(), 2);
    assert!(of_column(&changes, "tag").is_empty());
    assert!(changes.iter().all(verifies));
}

#[test]
fn a_column_renamed_to_and_from_a_no_sync_name_stops_and_starts_shipping() {
    let growing = GrowingSource::with(&[ITEMS]);
    let db = Database::open(Fixture::with_source(growing.clone()).config).unwrap();
    insert_two(&db);
    growing.add(
        "0002_local",
        "ALTER TABLE items RENAME COLUMN tag TO tag_no_sync;",
    );
    db.apply_migrations().unwrap();
    let map = hlcs(&db, "items", "a");
    assert!(map.get("tag").is_none() && map.get("tag_no_sync").is_none());
    assert!(shipped(&db, "items").iter().all(verifies));

    growing.add(
        "0003_shared",
        "ALTER TABLE items RENAME COLUMN tag_no_sync TO tag;",
    );
    db.apply_migrations().unwrap();
    assert_eq!(hlcs(&db, "items", "a")["tag"], JsonValue::from("0/1"));
    let changes = shipped(&db, "items");
    assert_eq!(of_column(&changes, "tag").len(), 2);
    assert!(changes.iter().all(verifies));
}
