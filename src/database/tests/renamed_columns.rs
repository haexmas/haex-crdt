//! A column renamed in a schema-mode write keeps its values in sync (spec 007, US1): every
//! row's HLC and signature move to the new name, the value is signed again under it with the
//! unchanged HLC, and a store that asks for everything receives it.

use std::sync::Arc;

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::params;
use serde_json::Value as JsonValue;

use super::super::*;
use super::resend_support::verifies;
use super::{source, Fixture};
use crate::crdt::columns::COLUMN_HLCS_COLUMN;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, tag TEXT);",
);
const RENAMED: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT, label TEXT);",
);
const SCHEMA: GuardedWriteOptions = GuardedWriteOptions {
    schema_mode: true,
    local: false,
};

fn allow_all() -> SqlGuard {
    let _: Option<AuthAction<'_>> = None;
    SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    }
}

/// A store with `rows` rows in `items`, `tag` = `tag<n>`.
pub(super) fn store(rows: usize) -> Database {
    let db = Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap();
    db.write(|tx| {
        for n in 0..rows {
            tx.execute(
                "INSERT INTO items (id, body, tag) VALUES (?1, 'b', ?2)",
                params![format!("r{n}"), format!("tag{n}")],
            )?;
        }
        Ok(())
    })
    .unwrap();
    db
}

/// Runs `statements` in one schema-mode write.
pub(super) fn schema(db: &Database, statements: &[&str]) -> crate::Result<()> {
    db.write_guarded_with(&allow_all(), SCHEMA, |tx| {
        for sql in statements {
            tx.execute(sql, params![])?;
        }
        Ok(())
    })
}

/// The HLC map of row `id` of `table`.
pub(super) fn hlcs(db: &Database, table: &str, id: &str) -> JsonValue {
    let text: String = db
        .with_locked_conn(|conn| {
            conn.query_row(
                &format!("SELECT {COLUMN_HLCS_COLUMN} FROM \"{table}\" WHERE id = ?1"),
                [id],
                |r| r.get(0),
            )
            .map_err(crate::Error::from)
        })
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

pub(super) fn shipped(db: &Database, table: &str) -> Vec<ColumnChange> {
    db.scan_table_for_local_changes(table, None, ScanFilters::default())
        .unwrap()
}

pub(super) fn of_column<'a>(changes: &'a [ColumnChange], column: &str) -> Vec<&'a ColumnChange> {
    changes.iter().filter(|c| c.column_name == column).collect()
}

#[test]
fn a_rename_carries_every_value_with_its_hlc_and_a_valid_signature() {
    let a = store(1000);
    let before: Vec<JsonValue> = (0..1000)
        .map(|n| hlcs(&a, "items", &format!("r{n}"))["tag"].clone())
        .collect();
    schema(&a, &["ALTER TABLE items RENAME COLUMN tag TO label"]).unwrap();

    for (n, hlc) in before.iter().enumerate() {
        let map = hlcs(&a, "items", &format!("r{n}"));
        assert_eq!(&map["label"], hlc, "row r{n} keeps its HLC");
        assert!(
            map.get("tag").is_none(),
            "row r{n} has no entry under the old name"
        );
    }
    let changes = shipped(&a, "items");
    assert!(of_column(&changes, "tag").is_empty());
    let labels = of_column(&changes, "label");
    assert_eq!(labels.len(), 1000);
    assert!(
        labels.iter().all(|c| verifies(c)),
        "every moved value verifies"
    );

    let b = Database::open(Fixture::with_source(source(&[RENAMED])).config).unwrap();
    b.apply_remote_changes(changes).unwrap();
    let held: i64 = b
        .with_locked_conn(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM items WHERE label = 'tag' || substr(id, 2)",
                [],
                |r| r.get(0),
            )
            .map_err(crate::Error::from)
        })
        .unwrap();
    assert_eq!(
        held, 1000,
        "the other store holds every value under the new name"
    );
}

#[test]
fn a_failed_or_rolled_back_rename_moves_nothing() {
    let a = store(2);
    let before = hlcs(&a, "items", "r0");
    // `body` exists: SQLite refuses the rename.
    assert!(schema(&a, &["ALTER TABLE items RENAME COLUMN tag TO body"]).is_err());
    assert_eq!(hlcs(&a, "items", "r0"), before);

    let rolled_back: crate::Result<()> = a.write_guarded_with(&allow_all(), SCHEMA, |tx| {
        tx.execute("ALTER TABLE items RENAME COLUMN tag TO label", params![])?;
        Err(crate::Error::consumer("rolled back"))
    });
    assert!(rolled_back.is_err());
    assert_eq!(hlcs(&a, "items", "r0"), before);
    assert_eq!(of_column(&shipped(&a, "items"), "tag").len(), 2);
}

#[test]
fn a_column_written_and_renamed_in_one_transaction_is_signed_under_the_new_name() {
    let a = store(1);
    schema(
        &a,
        &[
            "UPDATE items SET tag = 'fresh' WHERE id = 'r0'",
            "ALTER TABLE items RENAME COLUMN tag TO label",
        ],
    )
    .unwrap();
    let changes = shipped(&a, "items");
    let label = of_column(&changes, "label");
    assert_eq!(label.len(), 1);
    assert_eq!(label[0].value, JsonValue::from("fresh"));
    assert!(verifies(label[0]));
}

#[test]
fn chained_and_swapped_renames_end_under_the_final_names() {
    let a = store(1);
    let before = hlcs(&a, "items", "r0");
    schema(
        &a,
        &[
            "ALTER TABLE items RENAME COLUMN tag TO mid",
            "ALTER TABLE items RENAME COLUMN mid TO label",
        ],
    )
    .unwrap();
    assert_eq!(hlcs(&a, "items", "r0")["label"], before["tag"]);

    a.write(|tx| tx.execute("UPDATE items SET body = 'newer' WHERE id = 'r0'", &[]))
        .unwrap();
    let before = hlcs(&a, "items", "r0");
    schema(
        &a,
        &[
            "ALTER TABLE items RENAME COLUMN label TO tmp",
            "ALTER TABLE items RENAME COLUMN body TO label",
            "ALTER TABLE items RENAME COLUMN tmp TO body",
        ],
    )
    .unwrap();
    let after = hlcs(&a, "items", "r0");
    assert_eq!(after["label"], before["body"]);
    assert_eq!(after["body"], before["label"]);
    assert!(shipped(&a, "items").iter().all(verifies));
}

#[test]
fn a_column_and_its_table_renamed_together_keep_their_values() {
    let a = store(1);
    let before = hlcs(&a, "items", "r0");
    schema(
        &a,
        &[
            "ALTER TABLE items RENAME TO things",
            "ALTER TABLE things RENAME COLUMN tag TO label",
        ],
    )
    .unwrap();
    assert_eq!(hlcs(&a, "things", "r0")["label"], before["tag"]);
    let changes = shipped(&a, "things");
    // The table rename queued every column, and the entry follows the column
    // rename: `label` ships like a column that kept its name.
    assert!(!of_column(&changes, "label").is_empty());
    assert_eq!(
        of_column(&changes, "label").len(),
        of_column(&changes, "body").len()
    );
    assert!(of_column(&changes, "tag").is_empty());
    assert!(changes.iter().all(verifies));
}

#[test]
fn a_renamed_column_keeps_its_hlc_while_an_added_one_gets_the_baseline() {
    let a = store(1);
    let before = hlcs(&a, "items", "r0");
    schema(
        &a,
        &[
            "ALTER TABLE items ADD COLUMN extra TEXT DEFAULT 'x'",
            "ALTER TABLE items RENAME COLUMN tag TO label",
        ],
    )
    .unwrap();
    let after = hlcs(&a, "items", "r0");
    assert_eq!(after["label"], before["tag"]);
    assert_eq!(after["extra"], JsonValue::from("0/1"));
}

#[test]
fn a_rename_of_a_crdt_metadata_column_stays_refused() {
    let a = store(1);
    let sql = format!("ALTER TABLE items RENAME COLUMN {COLUMN_HLCS_COLUMN} TO x");
    assert!(schema(&a, &[sql.as_str()]).is_err());
}

#[test]
fn a_rename_that_changes_only_the_case_keeps_the_value_signed() {
    let a = store(1);
    let before = hlcs(&a, "items", "r0");
    schema(&a, &["ALTER TABLE items RENAME COLUMN tag TO TAG"]).unwrap();
    assert_eq!(hlcs(&a, "items", "r0")["TAG"], before["tag"]);
    assert!(shipped(&a, "items").iter().all(verifies));

    schema(
        &a,
        &[
            "UPDATE items SET TAG = 'fresh' WHERE id = 'r0'",
            "ALTER TABLE items RENAME COLUMN TAG TO Tag",
        ],
    )
    .unwrap();
    let changes = shipped(&a, "items");
    let tag = of_column(&changes, "Tag");
    assert_eq!(tag.len(), 1);
    assert_eq!(tag[0].value, "fresh");
    assert!(changes.iter().all(verifies));
}
