//! A consumer moves its own held groups and progress into the crate (spec
//! 002, R10, FR-024).

use uuid::Uuid;

use super::held_support::{flat, store, GrowingSource};
use crate::{HeldReason, ImportedGroup, ProgressVector};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const NOTE: (&str, &str) = ("0002_note", "ALTER TABLE items ADD COLUMN note TEXT;");

#[test]
fn imported_groups_are_listed_retried_and_released_like_held_ones() {
    let b = store(GrowingSource::with(&[ITEMS, NOTE]));
    b.write("INSERT INTO items (id, title, note) VALUES ('a', 't', 'n')");
    let changes = flat(&b.groups(&["items"]));
    let source = GrowingSource::with(&[ITEMS]);
    let a = store(source.clone());

    let imported =
        a.db.import_held(vec![ImportedGroup {
            changes: changes.clone(),
            scope: Some("ext".into()),
            reason: HeldReason::Policy("parked by the consumer".into()),
            refetch: false,
        }])
        .unwrap();
    assert_eq!(imported, 1);
    let held = a.held();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].hlc, changes[0].hlc_timestamp);
    assert_eq!(held[0].scope.as_deref(), Some("ext"));
    assert!(
        a.db.progress().unwrap().is_empty(),
        "importing applies nothing"
    );

    source.add(NOTE.0, NOTE.1);
    let report = a.db.apply_migrations().unwrap();
    assert_eq!(report.retry.unwrap().unwrap().released.len(), 1);
    assert_eq!(
        a.text("SELECT note FROM items WHERE id = 'a'").as_deref(),
        Some("n")
    );
}

#[test]
fn a_group_with_two_hlcs_fails_the_whole_import() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 't')");
    b.write("INSERT INTO items (id, title) VALUES ('b', 't')");
    let a = store(GrowingSource::with(&[ITEMS]));
    let group = |changes| ImportedGroup {
        changes,
        scope: None,
        reason: HeldReason::AfterHeld,
        refetch: false,
    };
    let groups = b.groups(&["items"]);
    let result =
        a.db.import_held(vec![group(groups[0].clone()), group(flat(&groups))]);
    assert!(result.is_err());
    assert!(a.held().is_empty(), "nothing of a failed import is stored");
}

#[test]
fn imported_progress_is_raised_only() {
    let a = store(GrowingSource::with(&[ITEMS]));
    let origin = Uuid::new_v4();
    let at = |hlc: &str| ProgressVector::from([(origin, format!("{hlc}/{origin}"))]);

    a.db.import_progress(&at("0000000000000002")).unwrap();
    a.db.import_progress(&at("0000000000000001")).unwrap();
    assert_eq!(a.db.progress().unwrap(), at("0000000000000002"));
}
