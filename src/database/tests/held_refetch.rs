//! A group the policy marks for a fresh copy is requested again at the next
//! pull and replaced by it, or dropped once its origin passed it without one
//! (spec 002, US5, FR-016, FR-021).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::Connection;

use super::held_support::{flat, store, store_with, GrowingSource, Store};
use crate::crdt::hlc::hlc_origin;
use crate::crdt::scanner::ColumnChange;
use crate::table_names::TABLE_HELD_GROUPS;
use crate::{hlc_just_below, GroupView, HeldReason, Hold, HoldPolicy, ProgressVector};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const NOTE: (&str, &str) = ("0002_note", "ALTER TABLE items ADD COLUMN note TEXT;");
/// This store's own version of the column: `remark` instead of `note`.
const REMARK: (&str, &str) = ("0002_remark", "ALTER TABLE items ADD COLUMN remark TEXT;");

/// Once this store has renamed `note`, a group writing it can never apply
/// as it is: it asks for a fresh copy.
#[derive(Default)]
struct Renamed(AtomicBool);

impl HoldPolicy for Renamed {
    fn hold(&self, _conn: &Connection, group: &GroupView<'_>) -> crate::Result<Option<Hold>> {
        let writes_note = group.changes.iter().any(|c| c.column_name == "note");
        Ok((writes_note && self.0.load(Ordering::SeqCst)).then_some(Hold::Refetch))
    }
}

/// B's group writing `note`, and a store A that holds it for a fresh copy.
fn marked() -> (Vec<ColumnChange>, Store, Arc<Renamed>) {
    let b = store(GrowingSource::with(&[ITEMS, NOTE]));
    b.write("INSERT INTO items (id, title, note) VALUES ('a', 't', 'n')");
    let group = flat(&b.groups(&["items"]));

    let renamed = Arc::new(Renamed::default());
    let policy: Arc<dyn HoldPolicy> = renamed.clone();
    let source = GrowingSource::with(&[ITEMS]);
    let a = store_with(source.clone(), |config| config.hold_policy = policy);
    let outcome = a.db.apply_remote_changes(group.clone()).unwrap();
    assert!(matches!(
        outcome.groups.held[0].reason,
        HeldReason::MissingColumn { .. }
    ));

    // The migration names the column differently; the automatic retry asks
    // the policy, which now wants a fresh copy.
    renamed.0.store(true, Ordering::SeqCst);
    source.add(REMARK.0, REMARK.1);
    let report = a.db.apply_migrations().unwrap();
    let held = report.retry.expect("the group was held").unwrap().held;
    assert_eq!(held[0].reason, HeldReason::Refetch);
    assert!(a.held()[0].refetch);
    (group, a, renamed)
}

fn renamed_copy(group: &[ColumnChange], column: &str) -> Vec<ColumnChange> {
    group
        .iter()
        .cloned()
        .map(|mut c| {
            if c.column_name == "note" {
                c.column_name = column.to_string();
                // The fresh copy is a new change, signed by its sender.
                c = super::signed(c);
            }
            c
        })
        .collect()
}

#[test]
fn a_marked_group_is_requested_again_and_replaced_by_the_fresh_copy() {
    let (group, a, _renamed) = marked();
    let hlc = group[0].hlc_timestamp.clone();
    let origin = hlc_origin(&hlc).unwrap();

    // US5-1: the pull asks from just below the group; progress is unchanged.
    let request = a.db.begin_pull().unwrap();
    assert_eq!(request[&origin], hlc_just_below(&hlc).unwrap());
    assert_eq!(a.db.progress().unwrap()[&origin], hlc);

    // The fresh copy writes the column under its new name and applies.
    let outcome =
        a.db.apply_remote_changes(renamed_copy(&group, "remark"))
            .unwrap();
    assert_eq!(outcome.groups.released.len(), 1);
    assert!(a.held().is_empty());
    assert_eq!(
        a.text("SELECT remark FROM items WHERE id = 'a'").as_deref(),
        Some("n")
    );
}

#[test]
fn a_fresh_copy_held_again_replaces_the_marked_group() {
    let (group, a, _renamed) = marked();
    a.db.apply_remote_changes(renamed_copy(&group, "later"))
        .unwrap();

    let held = a.held();
    assert_eq!(held.len(), 1);
    assert!(!held[0].refetch, "the copy replaced the marked group");
    assert_eq!(
        held[0].reason,
        HeldReason::MissingColumn {
            table: "items".into(),
            column: "later".into()
        }
    );
}

#[test]
fn a_pull_that_passes_the_group_without_a_copy_drops_it() {
    let (group, a, _renamed) = marked();
    let hlc = group[0].hlc_timestamp.clone();
    let origin = hlc_origin(&hlc).unwrap();

    // US5-3: a pull that does not reach the group keeps the mark.
    a.db.begin_pull().unwrap();
    let short = ProgressVector::from([(origin, hlc_just_below(&hlc).unwrap())]);
    a.db.finish_pull(&short).unwrap();
    assert_eq!(a.held().len(), 1);

    // US5-2: the origin passed it and sent no copy: it was overwritten
    // there, so nothing is left to wait for.
    a.db.begin_pull().unwrap();
    a.db.finish_pull(&ProgressVector::from([(origin, hlc)]))
        .unwrap();
    assert!(a.held().is_empty());
}

#[test]
fn a_same_hlc_stranger_copy_preserves_the_refetch_marked_payload_and_receipt() {
    let (group, a, _renamed) = marked();
    let hlc = group[0].hlc_timestamp.clone();
    let origin = hlc_origin(&hlc).unwrap();
    a.db.begin_pull().unwrap();

    let stranger: Vec<_> = group
        .iter()
        .cloned()
        .map(|mut change| {
            if change.column_name == "title" {
                change.value = serde_json::json!("untrusted replacement");
                change = super::signed_apply::signed_by("stranger", change);
            }
            change
        })
        .collect();
    let outcome = a.db.apply_remote_changes(stranger).unwrap();
    assert_eq!(outcome.report.held, group.len());
    let (stored, received): (Vec<u8>, i64) =
        a.db.with_locked_conn(|conn| {
            conn.query_row(
                &format!("SELECT changes, received FROM {TABLE_HELD_GROUPS}"),
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(crate::db::error::DatabaseError::from)
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Vec<ColumnChange>>(&stored).unwrap(),
        group
    );
    assert_eq!(received, 1);

    a.db.finish_pull(&ProgressVector::from([(origin, hlc)]))
        .unwrap();
    assert_eq!(a.held().len(), 1);
    assert!(a.held()[0].refetch);
}

#[test]
fn a_partial_replay_keeps_the_pending_field_until_migration() {
    let base = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
    );
    let sender = store(GrowingSource::with(&[base, NOTE]));
    sender.write("INSERT INTO items (id,title,body,note) VALUES ('x','title','body','pending')");
    let group = flat(&sender.groups(&["items"]));
    let source = GrowingSource::with(&[base]);
    let target = store(source.clone());
    target.db.apply_remote_changes(group.clone()).unwrap();

    // A relay changed the note. Its first page still carries the original
    // transaction timestamp but no longer includes that column.
    let relay = store(GrowingSource::with(&[base, NOTE]));
    relay.db.apply_remote_changes(group).unwrap();
    relay.write("UPDATE items SET note='later' WHERE id='x'");
    let scanned = relay
        .db
        .scan_table_for_local_changes("items", None, crate::ScanFilters::default())
        .unwrap();
    let (partial, more) = crate::paginate_changes(scanned, 1);
    assert!(more);
    assert_eq!(partial.len(), 2);
    assert!(partial.iter().all(|c| c.column_name != "note"));
    for _ in 0..2 {
        let replay = target.db.apply_remote_changes(partial.clone()).unwrap();
        assert_eq!(replay.groups.held.len(), 1);
        assert_eq!(target.count("SELECT COUNT(*) FROM items"), 0);
    }
    source.add(NOTE.0, NOTE.1);
    target.db.apply_migrations().unwrap();
    assert_eq!(
        target.text("SELECT note FROM items"),
        Some("pending".into())
    );
    assert!(target.held().is_empty());
}

#[test]
fn a_copy_that_does_not_verify_is_not_the_fresh_copy_a_pull_brought() {
    let (group, a, _renamed) = marked();
    let hlc = group[0].hlc_timestamp.clone();
    let origin = hlc_origin(&hlc).unwrap();
    a.db.begin_pull().unwrap();

    let mut altered = group.clone();
    altered[0].value = serde_json::json!("changed in transit");
    let outcome = a.db.apply_remote_changes(altered).unwrap();
    assert_eq!(outcome.groups.refused.len(), 1);

    a.db.finish_pull(&ProgressVector::from([(origin, hlc)]))
        .unwrap();
    assert_eq!(a.held().len(), 1, "the trusted original is still held");
}

#[test]
fn a_refused_copy_does_not_keep_the_group_past_a_later_pull_without_one() {
    let (group, a, _renamed) = marked();
    let hlc = group[0].hlc_timestamp.clone();
    let served = ProgressVector::from([(hlc_origin(&hlc).unwrap(), hlc)]);
    a.db.begin_pull().unwrap();
    let mut altered = group.clone();
    altered[0].value = serde_json::json!("changed in transit");
    a.db.apply_remote_changes(altered).unwrap();
    a.db.finish_pull(&served).unwrap();
    assert_eq!(a.held().len(), 1);

    a.db.begin_pull().unwrap();
    a.db.finish_pull(&served).unwrap();

    assert!(a.held().is_empty());
}
