//! Per-origin progress advances with what was applied or held, in the same
//! transaction, and never decreases (spec 002, US2, FR-019 to FR-021).

use super::held_support::{flat, store, GrowingSource};
use crate::ProgressVector;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, body TEXT);",
);

fn newest(groups: &[Vec<crate::ColumnChange>]) -> String {
    groups.last().unwrap()[0].hlc_timestamp.clone()
}

#[test]
fn an_applied_batch_raises_its_origin_to_its_newest_group() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 'x')");
    b.write("INSERT INTO items (id, title) VALUES ('b', 'y')");
    let groups = b.groups(&["items"]);
    let a = store(GrowingSource::with(&[ITEMS]));
    assert!(a.db.progress().unwrap().is_empty());

    a.db.apply_remote_changes(flat(&groups)).unwrap();

    assert_eq!(
        a.db.progress().unwrap(),
        ProgressVector::from([(b.fx.device, newest(&groups))])
    );
}

#[test]
fn a_held_group_counts_as_received() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title, body) VALUES ('a', 'x', 'text')");
    b.write("UPDATE items SET title = 'y' WHERE id = 'a'");
    let groups = b.groups(&["items"]);
    let a = store(GrowingSource::with(&[ITEMS]));

    let outcome = a.db.apply_remote_changes(groups[0].clone()).unwrap();

    assert_eq!(outcome.groups.held.len(), 1);
    assert_eq!(
        a.db.progress().unwrap()[&b.fx.device],
        groups[0][0].hlc_timestamp
    );
}

#[test]
fn a_failed_batch_changes_no_progress() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 'x')");
    let mut changes = flat(&b.groups(&["items"]));
    let a = store(GrowingSource::with(&[ITEMS]));
    changes.push(crate::ColumnChange {
        table_name: "bad name".into(),
        ..changes[0].clone()
    });

    assert!(a.db.apply_remote_changes(changes).is_err());

    assert!(a.db.progress().unwrap().is_empty());
}

#[test]
fn progress_never_decreases() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 'x')");
    b.write("INSERT INTO items (id, title) VALUES ('b', 'y')");
    let groups = b.groups(&["items"]);
    let a = store(GrowingSource::with(&[ITEMS]));

    a.db.apply_remote_changes(groups[1].clone()).unwrap();
    a.db.apply_remote_changes(groups[0].clone()).unwrap();

    assert_eq!(a.db.progress().unwrap()[&b.fx.device], newest(&groups));
}

#[test]
fn finishing_a_pull_raises_origins_to_what_the_peer_served() {
    let a = store(GrowingSource::with(&[ITEMS]));
    let origin = uuid::Uuid::new_v4();
    let node = format!("{:x}", u128::from_le_bytes(*origin.as_bytes()));
    let served = ProgressVector::from([(origin, format!("100/{node}"))]);

    a.db.begin_pull().unwrap();
    a.db.finish_pull(&served).unwrap();
    assert_eq!(a.db.progress().unwrap(), served);

    let older = ProgressVector::from([(origin, format!("50/{node}"))]);
    a.db.finish_pull(&older).unwrap();
    assert_eq!(a.db.progress().unwrap(), served, "never lowered");
}
