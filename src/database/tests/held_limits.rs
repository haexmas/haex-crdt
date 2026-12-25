//! A full hold scope refuses groups without dropping anything, and progress
//! waits below them (spec 002, US4, FR-017, FR-018, US2-3, R5, R7).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::Connection;

use super::held_support::{assert_accounted, flat, store, store_with, GrowingSource};
use crate::crdt::hlc::hlc_origin;
use crate::crdt::scanner::group_bytes;
use crate::{compare_hlc_strings, GroupView, Hold, HoldLimits, HoldPolicy};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const NOTES: (&str, &str) = (
    "0002_ext_notes",
    "CREATE TABLE ext_notes (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
);

/// Scope `ext` for the `ext_` tables, every group of which it holds.
struct HoldExt;

impl HoldPolicy for HoldExt {
    fn scope(&self, table_name: &str) -> Option<String> {
        table_name.starts_with("ext_").then(|| "ext".to_string())
    }

    fn hold(&self, _conn: &Connection, group: &GroupView<'_>) -> crate::Result<Option<Hold>> {
        Ok((group.scope == Some("ext")).then(|| Hold::Reason("not installed".into())))
    }
}

#[test]
fn a_full_scope_refuses_without_dropping_and_progress_waits_below() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', 'one')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n2', 'two')");
    b.write("INSERT INTO items (id, title) VALUES ('a', 'after')");
    let groups = b.groups(&["ext_notes", "items"]);
    let (n1, n2, a_group) = (&groups[0], &groups[1], &groups[2]);
    let origin_b = hlc_origin(&n1[0].hlc_timestamp).unwrap();

    let c = store(GrowingSource::with(&[ITEMS, NOTES]));
    c.write("INSERT INTO items (id, title) VALUES ('c', 'other origin')");
    let c_group = c.groups(&["items"]).remove(0);
    let origin_c = hlc_origin(&c_group[0].hlc_timestamp).unwrap();

    // Room for n1, not for n2 as well.
    let limit = group_bytes(n1) + group_bytes(n2) - 1;
    let policy: Arc<dyn HoldPolicy> = Arc::new(HoldExt);
    let a = store_with(GrowingSource::with(&[ITEMS, NOTES]), |config| {
        config.hold_policy = policy;
        config.hold_limits = HoldLimits {
            per_scope_bytes: limit,
            unscoped_bytes: limit,
        };
    });

    let mut batch = flat(&groups);
    batch.extend(c_group.clone());
    let outcome = a.db.apply_remote_changes(batch.clone()).unwrap();
    assert_accounted(&outcome, batch.len(), 0);

    // US4-1, FR-018: n2 is refused and named with its full scope; US4-2:
    // the later group of its origin is refused too, though it would apply.
    let refused: Vec<(&str, Option<&str>)> = outcome
        .groups
        .refused
        .iter()
        .map(|r| (r.hlc.as_str(), r.scope.as_deref()))
        .collect();
    assert_eq!(
        refused,
        [
            (n2[0].hlc_timestamp.as_str(), Some("ext")),
            (a_group[0].hlc_timestamp.as_str(), None)
        ]
    );
    assert!(outcome.groups.refused.iter().all(|r| r.origin == origin_b));
    assert_eq!(a.held().len(), 1, "n1 is held, n2 is not");
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'a'"), 0);
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'c'"), 1);

    // US2-3: the other origin's progress covers its batch; the refused one
    // stops below the refused group.
    let progress = a.db.progress().unwrap();
    assert_eq!(progress[&origin_c], c_group[0].hlc_timestamp);
    assert_eq!(
        compare_hlc_strings(&progress[&origin_b], &n2[0].hlc_timestamp),
        std::cmp::Ordering::Less
    );

    // US4-3: n1 arriving again is held once, not refused for its own bytes.
    let again = a.db.apply_remote_changes(n1.clone()).unwrap();
    assert!(again.groups.refused.is_empty());
    assert_eq!(a.held().len(), 1);

    // A later call of the same pull applies `a`, but progress stays below
    // the floor, so the next pull asks for n2 again.
    a.db.apply_remote_changes(a_group.clone()).unwrap();
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'a'"), 1);
    let progress = a.db.progress().unwrap();
    assert_eq!(
        compare_hlc_strings(&progress[&origin_b], &n2[0].hlc_timestamp),
        std::cmp::Ordering::Less
    );

    // The next pull: the floor is gone, space was freed, n2 is held.
    let n1_hlc = n1[0].hlc_timestamp.clone();
    assert_eq!(a.db.discard_held(Some("ext"), &n1_hlc).unwrap(), 1);
    let request = a.db.begin_pull().unwrap();
    assert_eq!(request[&origin_b], progress[&origin_b]);
    let resent = a.db.apply_remote_changes(n2.clone()).unwrap();
    assert!(resent.groups.refused.is_empty());
    assert_eq!(a.held().len(), 1);
    assert_eq!(a.db.progress().unwrap()[&origin_b], n2[0].hlc_timestamp);
}

/// A group the second pass refuses puts the later groups of its origin
/// behind it, also those the first pass left to apply (R5). `m1` and `m2`
/// each fail a check, one round apart, and go to the second pass; `m1` is
/// held there, `m2` no longer fits, and `m3`, valid, waits below `m2`.
#[test]
fn a_refusal_in_the_second_pass_stops_the_later_groups_of_its_origin() {
    let lax = (
        "0001_nums",
        "CREATE TABLE nums (id TEXT PRIMARY KEY NOT NULL, n INTEGER);",
    );
    let strict = (
        "0001_nums",
        "CREATE TABLE nums (id TEXT PRIMARY KEY NOT NULL, n INTEGER CHECK (n < 10));",
    );
    let b = store(GrowingSource::with(&[lax]));
    b.write("INSERT INTO nums (id, n) VALUES ('m1', 41)");
    b.write("INSERT INTO nums (id, n) VALUES ('m2', 42)");
    b.write("INSERT INTO nums (id, n) VALUES ('m3', 1)");
    let groups = b.groups(&["nums"]);

    let limit = group_bytes(&groups[0]) + group_bytes(&groups[1]) - 1;
    let a = store_with(GrowingSource::with(&[strict]), |config| {
        config.hold_limits = HoldLimits {
            per_scope_bytes: limit,
            unscoped_bytes: limit,
        };
    });

    let batch = flat(&groups);
    let outcome = a.db.apply_remote_changes(batch.clone()).unwrap();

    assert_accounted(&outcome, batch.len(), 0);
    assert_eq!(a.held().len(), 1, "m1 is held");
    let refused: Vec<&str> = outcome
        .groups
        .refused
        .iter()
        .map(|r| r.hlc.as_str())
        .collect();
    assert_eq!(
        refused,
        [
            groups[1][0].hlc_timestamp.as_str(),
            groups[2][0].hlc_timestamp.as_str()
        ]
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM nums WHERE id = 'm3'"), 0);
}

#[test]
fn a_partial_replay_cannot_grow_a_stored_group_past_the_limit() {
    let sender = store(GrowingSource::with(&[ITEMS]));
    sender.write("INSERT INTO items (id,title) VALUES ('x','one'),('y','two')");
    let group = flat(&sender.groups(&["items"]));
    assert_eq!(group[0].delivery_hlc(), group[1].delivery_hlc());
    let source = GrowingSource::with(&[]);
    let target = store_with(source.clone(), |config| {
        config.hold_limits.unscoped_bytes = group_bytes(&group[..1])
    });
    target.db.apply_remote_changes(group[..1].to_vec()).unwrap();
    let outcome = target.db.apply_remote_changes(group[1..].to_vec()).unwrap();
    assert_eq!(outcome.groups.refused.len(), 1);
    source.add(ITEMS.0, ITEMS.1);
    target.db.apply_migrations().unwrap();
    assert_eq!(
        target.text("SELECT title FROM items"),
        group[0].value.as_str().map(String::from)
    );
}

#[test]
fn a_refused_group_stays_requested_until_a_pull_brings_it() {
    let sender = store(GrowingSource::with(&[ITEMS]));
    sender.write("INSERT INTO items (id,title) VALUES ('x','one'),('y','two')");
    let group = flat(&sender.groups(&["items"]));
    let origin = hlc_origin(&group[0].hlc_timestamp).unwrap();
    let target = store_with(GrowingSource::with(&[]), |config| {
        config.hold_limits.unscoped_bytes = group_bytes(&group[..1])
    });
    target.db.apply_remote_changes(group[..1].to_vec()).unwrap();
    let outcome = target.db.apply_remote_changes(group[1..].to_vec()).unwrap();
    assert_eq!(outcome.groups.refused.len(), 1);

    let first = target.db.begin_pull().unwrap();
    assert_eq!(
        compare_hlc_strings(&first[&origin], &group[0].hlc_timestamp),
        std::cmp::Ordering::Less
    );
    // The connection drops before any page arrives.
    let second = target.db.begin_pull().unwrap();
    assert_eq!(second[&origin], first[&origin]);
}

#[test]
fn a_group_of_an_unknown_signer_behind_a_refused_one_is_refused_too() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', hex(zeroblob(2000)))");
    b.write("INSERT INTO items (id, title) VALUES ('a', 'after')");
    let groups = b.groups(&["ext_notes", "items"]);
    let stranger: Vec<_> = groups[1]
        .iter()
        .cloned()
        .map(|change| super::signed_apply::signed_by("stranger", change))
        .collect();
    let limit = group_bytes(&groups[0]) - 1;
    let a = store_with(GrowingSource::with(&[ITEMS]), |config| {
        config.hold_limits.unscoped_bytes = limit
    });

    let mut batch = groups[0].clone();
    batch.extend(stranger);
    let outcome = a.db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.groups.refused.len(), 2);
    assert!(a.held().is_empty());
}

#[test]
fn a_group_of_an_unknown_signer_before_a_refused_one_is_still_held() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 'first')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', hex(zeroblob(2000)))");
    let groups = b.groups(&["ext_notes", "items"]);
    let mut batch: Vec<_> = groups[0]
        .iter()
        .cloned()
        .map(|change| super::signed_apply::signed_by("stranger", change))
        .collect();
    batch.extend(groups[1].clone());
    let limit = group_bytes(&groups[1]) - 1;
    let a = store_with(GrowingSource::with(&[ITEMS]), |config| {
        config.hold_limits.unscoped_bytes = limit
    });

    let outcome = a.db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.groups.refused.len(), 1);
    assert_eq!(a.held().len(), 1);
}

#[test]
fn a_completed_pull_ends_the_request_for_a_refused_group() {
    let sender = store(GrowingSource::with(&[ITEMS]));
    sender.write("INSERT INTO items (id,title) VALUES ('x','one'),('y','two')");
    let group = flat(&sender.groups(&["items"]));
    let origin = hlc_origin(&group[0].hlc_timestamp).unwrap();
    let source = GrowingSource::with(&[]);
    let target = store_with(source.clone(), |config| {
        config.hold_limits.unscoped_bytes = group_bytes(&group[..1])
    });
    target.db.apply_remote_changes(group[..1].to_vec()).unwrap();
    target.db.apply_remote_changes(group[1..].to_vec()).unwrap();

    target.db.begin_pull().unwrap();
    assert_ne!(
        target.db.served_progress().unwrap().get(&origin),
        Some(&group[0].hlc_timestamp)
    );
    source.add(ITEMS.0, ITEMS.1);
    target.db.apply_migrations().unwrap();
    target.db.apply_remote_changes(group.clone()).unwrap();
    // The sender adds its own origin to what it serves.
    let mut served = sender.db.served_progress().unwrap();
    served.insert(origin, group[0].hlc_timestamp.clone());
    target.db.finish_pull(&served).unwrap();

    assert_eq!(target.db.begin_pull().unwrap(), served);
    assert_eq!(target.db.served_progress().unwrap(), served);
}

/// Holds every group; the scope of all tables can change.
struct Moving(AtomicBool);

impl HoldPolicy for Moving {
    fn scope(&self, _table_name: &str) -> Option<String> {
        let moved = self.0.load(Ordering::Relaxed);
        Some(if moved { "new" } else { "old" }.to_string())
    }

    fn hold(&self, _conn: &Connection, _group: &GroupView<'_>) -> crate::Result<Option<Hold>> {
        Ok(Some(Hold::Reason("not installed".into())))
    }
}

#[test]
fn a_group_that_moves_to_a_scope_counts_against_its_limit() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, title) VALUES ('a', 'one')");
    let first = flat(&b.groups(&["items"]));
    b.write("UPDATE items SET title = 'two'");
    let second = flat(&b.groups(&["items"]));
    let both = group_bytes(&first) + group_bytes(&second);
    for (limit, held) in [(both - 1, 1), (both, 2)] {
        let policy = Arc::new(Moving(AtomicBool::new(false)));
        let shared: Arc<dyn HoldPolicy> = policy.clone();
        let a = store_with(GrowingSource::with(&[ITEMS]), |config| {
            config.hold_policy = shared;
            config.hold_limits.per_scope_bytes = limit;
        });
        a.db.apply_remote_changes(first.clone()).unwrap();
        policy.0.store(true, Ordering::Relaxed);
        let outcome = a.db.apply_remote_changes(second.clone()).unwrap();
        assert_eq!(a.held().len(), held, "{limit}");
        assert_eq!(a.held()[0].scope.as_deref(), Some("new"));
        assert_eq!(outcome.groups.refused.len(), 2 - held);
    }
}
