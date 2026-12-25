//! The consumer's hold policy holds groups with its own reason and scope;
//! later groups of the scope wait, other tables apply, and the consumer
//! retries, discards and lists them (spec 002, US3, FR-010 to FR-015).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use rusqlite::Connection;
use uuid::Uuid;

use super::held_support::{assert_accounted, flat, store, store_with, GrowingSource};
use crate::crdt::scanner::group_bytes;
use crate::{GroupView, HeldReason, Hold, HoldPolicy};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const NOTES: (&str, &str) = (
    "0002_ext_notes",
    "CREATE TABLE ext_notes (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
);

/// Scope `ext` for the `ext_` tables; holds a group writing note `n1` or
/// note `n3` while its flag is set.
#[derive(Default)]
struct Gate {
    n1: AtomicBool,
    n3: AtomicBool,
    asked: AtomicUsize,
}

impl HoldPolicy for Gate {
    fn scope(&self, table_name: &str) -> Option<String> {
        table_name.starts_with("ext_").then(|| "ext".to_string())
    }

    fn hold(&self, _conn: &Connection, group: &GroupView<'_>) -> crate::Result<Option<Hold>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let writes = |id: &str| {
            group
                .changes
                .iter()
                .any(|c| c.table_name == "ext_notes" && c.row_pks.contains(&format!("\"{id}\"")))
        };
        let blocked = (writes("n1") && self.n1.load(Ordering::SeqCst))
            || (writes("n3") && self.n3.load(Ordering::SeqCst));
        Ok(blocked.then(|| Hold::Reason("extension not ready".into())))
    }
}

#[test]
fn a_policy_holds_its_scope_and_the_consumer_retries_discards_and_lists() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', 'one')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n2', 'two')");
    b.write("INSERT INTO items (id, title) VALUES ('a', 'apart')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n3', 'three')");
    let groups = b.groups(&["items", "ext_notes"]);
    assert_eq!(groups.len(), 4);

    let gate = Arc::new(Gate::default());
    gate.n1.store(true, Ordering::SeqCst);
    gate.n3.store(true, Ordering::SeqCst);
    let source = GrowingSource::with(&[ITEMS, NOTES]);
    let policy: Arc<dyn HoldPolicy> = gate.clone();
    let a = store_with(source.clone(), |config| config.hold_policy = policy);

    // US3-1: n1 is held for the policy's reason, n2 queues behind it, the
    // unscoped table applies.
    let batch = flat(&groups);
    let outcome = a.db.apply_remote_changes(batch.clone()).unwrap();
    assert_accounted(&outcome, batch.len(), 0);
    let reasons: Vec<HeldReason> = outcome
        .groups
        .held
        .iter()
        .map(|g| g.reason.clone())
        .collect();
    assert_eq!(
        reasons,
        [
            HeldReason::Policy("extension not ready".into()),
            HeldReason::AfterHeld,
            HeldReason::Policy("extension not ready".into()),
        ]
    );
    assert_eq!(
        a.text("SELECT title FROM items WHERE id = 'a'").as_deref(),
        Some("apart")
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 0);

    // Listed with scope, origin, HLC, reason, size and tables.
    let held = a.held();
    assert_eq!(held.len(), 3);
    assert!(held.iter().all(|g| g.scope.as_deref() == Some("ext")
        && g.origin != Uuid::nil()
        && g.bytes > 0
        && g.tables == ["ext_notes"]));
    assert_eq!(held[0].hlc, groups[0][0].hlc_timestamp);

    // US3-2, US3-4: the policy lets n1 go; the retry applies the scope in
    // HLC order and stops at n3, still blocked.
    gate.n1.store(false, Ordering::SeqCst);
    let retry = a.db.retry_held().unwrap();
    assert_eq!(retry.released.len(), 2);
    assert_eq!(retry.held.len(), 1);
    assert!(retry.discarded.is_empty());
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 2);

    // R6: the automatic retry after a migration asks the policy again.
    let asked = gate.asked.load(Ordering::SeqCst);
    source.add(
        "0003_more",
        "CREATE TABLE ext_more (id TEXT PRIMARY KEY NOT NULL);",
    );
    let report = a.db.apply_migrations().unwrap();
    assert_eq!(report.retry.expect("n3 is held").unwrap().held.len(), 1);
    assert!(gate.asked.load(Ordering::SeqCst) > asked);

    // US3-3: discarding the scope up to n3 removes exactly it.
    let n3 = groups[3][0].hlc_timestamp.clone();
    assert_eq!(a.db.discard_held(Some("other"), &n3).unwrap(), 0);
    assert_eq!(a.db.discard_held(Some("ext"), &n3).unwrap(), 1);
    assert!(a.held().is_empty());
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 2);
}

#[test]
fn a_new_group_waits_behind_an_earlier_held_one_of_its_scope() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', 'one')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n2', 'two')");
    let groups = b.groups(&["ext_notes"]);

    let gate = Arc::new(Gate::default());
    gate.n1.store(true, Ordering::SeqCst);
    let policy: Arc<dyn HoldPolicy> = gate.clone();
    let a = store_with(GrowingSource::with(&[ITEMS, NOTES]), |config| {
        config.hold_policy = policy
    });

    // Two calls: the second finds the first group in the store.
    a.db.apply_remote_changes(groups[0].clone()).unwrap();
    let second = a.db.apply_remote_changes(groups[1].clone()).unwrap();
    assert_eq!(second.groups.held[0].reason, HeldReason::AfterHeld);

    // Released, the head takes its queue along in HLC order.
    gate.n1.store(false, Ordering::SeqCst);
    let retry = a.db.retry_held().unwrap();
    assert_eq!(retry.released.len(), 2);
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 2);
}

#[test]
fn a_batch_that_completes_the_head_of_a_scope_releases_its_queue() {
    const CARDS: (&str, &str) = (
        "0003_ext_cards",
        "CREATE TABLE ext_cards (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, note TEXT);",
    );
    let b = store(GrowingSource::with(&[ITEMS, NOTES, CARDS]));
    b.write("INSERT INTO ext_cards (id, title, note) VALUES ('c', 't1', 'n')");
    b.write("UPDATE ext_cards SET title = 't2' WHERE id = 'c'");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n9', 'nine')");
    let groups = b.groups(&["ext_cards", "ext_notes"]);
    assert_eq!(groups.len(), 3);

    let policy: Arc<dyn HoldPolicy> = Arc::new(Gate::default());
    let a = store_with(GrowingSource::with(&[ITEMS, NOTES, CARDS]), |config| {
        config.hold_policy = policy
    });

    // The insert's group lost `title` to the update: incomplete. The note
    // queues behind it.
    let first =
        a.db.apply_remote_changes(flat(&[groups[0].clone(), groups[2].clone()]))
            .unwrap();
    let reasons: Vec<HeldReason> = first.groups.held.iter().map(|g| g.reason.clone()).collect();
    assert_eq!(
        reasons,
        [
            HeldReason::IncompleteRow {
                table: "ext_cards".into()
            },
            HeldReason::AfterHeld
        ]
    );

    let second = a.db.apply_remote_changes(groups[1].clone()).unwrap();
    assert_accounted(&second, groups[1].len(), groups[0].len() + groups[2].len());
    assert_eq!(second.groups.released.len(), 2);
    assert!(a.held().is_empty());
    assert_eq!(a.text("SELECT title FROM ext_cards").as_deref(), Some("t2"));
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 1);
}

#[test]
fn a_held_group_whose_new_copy_is_refused_still_blocks_its_scope() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', 'one')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n2', 'two')");
    let groups = b.groups(&["ext_notes"]);

    let gate = Arc::new(Gate::default());
    gate.n1.store(true, Ordering::SeqCst);
    let policy: Arc<dyn HoldPolicy> = gate.clone();
    let a = store_with(GrowingSource::with(&[ITEMS, NOTES]), |config| {
        config.hold_policy = policy
    });
    a.db.apply_remote_changes(groups[0].clone()).unwrap();

    let mut altered = groups[0].clone();
    altered[0].value = serde_json::json!("changed in transit");
    altered.extend(groups[1].clone());
    let outcome = a.db.apply_remote_changes(altered).unwrap();

    assert_eq!(outcome.groups.refused.len(), 1);
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 0);
    assert_eq!(a.held().len(), 2);
    assert_eq!(outcome.groups.held[0].reason, HeldReason::AfterHeld);
}

const WIDE_NOTES: (&str, &str) = (
    "0002_ext_notes",
    "CREATE TABLE ext_notes (id TEXT PRIMARY KEY NOT NULL, body TEXT, extra TEXT);",
);

#[test]
fn a_held_group_that_cannot_grow_past_the_limit_still_blocks_its_scope() {
    let b = store(GrowingSource::with(&[ITEMS, WIDE_NOTES]));
    b.write("INSERT INTO ext_notes (id, body, extra) VALUES ('n1', 'one', hex(zeroblob(2000)))");
    let groups = b.groups(&["ext_notes"]);
    // Of another origin: the refusal itself already stops the sender's own.
    let c = store(GrowingSource::with(&[ITEMS, WIDE_NOTES]));
    c.write("INSERT INTO ext_notes (id, body) VALUES ('n2', 'two')");
    let later = c.groups(&["ext_notes"]);
    let gate = Arc::new(Gate::default());
    gate.n1.store(true, Ordering::SeqCst);
    let policy: Arc<dyn HoldPolicy> = gate;
    let limit = group_bytes(&groups[0]) - 1;
    let a = store_with(GrowingSource::with(&[ITEMS, WIDE_NOTES]), |config| {
        config.hold_policy = policy;
        config.hold_limits.per_scope_bytes = limit;
    });
    let (small, large): (Vec<_>, Vec<_>) = groups[0]
        .iter()
        .cloned()
        .partition(|c| c.column_name == "body");
    a.db.apply_remote_changes(small).unwrap();

    let mut batch = large;
    batch.extend(later[0].clone());
    let outcome = a.db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.groups.refused.len(), 1);
    assert_eq!(outcome.groups.held[0].reason, HeldReason::AfterHeld);
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 0);
}

/// The same refusal after a failed write: the stored group passes
/// classification and is only refused when its row is held again.
#[test]
fn a_group_refused_at_the_write_still_blocks_its_scope() {
    let lax = (
        "0001_ext_nums",
        "CREATE TABLE ext_nums (id TEXT PRIMARY KEY NOT NULL, n INTEGER, t TEXT);",
    );
    let strict = (
        "0001_ext_nums",
        "CREATE TABLE ext_nums (id TEXT PRIMARY KEY NOT NULL, n INTEGER CHECK (n < 10), t TEXT);",
    );
    let b = store(GrowingSource::with(&[lax]));
    b.write("INSERT INTO ext_nums (id, n, t) VALUES ('m1', 41, hex(zeroblob(2000)))");
    let groups = b.groups(&["ext_nums"]);
    let c = store(GrowingSource::with(&[lax]));
    c.write("INSERT INTO ext_nums (id, n) VALUES ('m2', 1)");
    let later = c.groups(&["ext_nums"]);
    let policy: Arc<dyn HoldPolicy> = Arc::new(Gate::default());
    let limit = group_bytes(&groups[0]) - 1;
    let a = store_with(GrowingSource::with(&[strict]), |config| {
        config.hold_policy = policy;
        config.hold_limits.per_scope_bytes = limit;
    });
    let (large, small): (Vec<_>, Vec<_>) = groups[0]
        .iter()
        .cloned()
        .partition(|c| c.column_name == "t");
    a.db.apply_remote_changes(small).unwrap();
    assert_eq!(a.held().len(), 1, "m1 is held for its check");

    let mut batch = large;
    batch.extend(later[0].clone());
    let outcome = a.db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.groups.refused.len(), 1);
    assert_eq!(outcome.groups.held[0].reason, HeldReason::AfterHeld);
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_nums"), 0);
}

#[test]
fn a_refused_copy_of_a_held_group_does_not_block_an_earlier_group() {
    let b = store(GrowingSource::with(&[ITEMS, NOTES]));
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n2', 'two')");
    b.write("INSERT INTO ext_notes (id, body) VALUES ('n1', 'one')");
    let groups = b.groups(&["ext_notes"]);
    let gate = Arc::new(Gate::default());
    gate.n1.store(true, Ordering::SeqCst);
    let policy: Arc<dyn HoldPolicy> = gate;
    let a = store_with(GrowingSource::with(&[ITEMS, NOTES]), |config| {
        config.hold_policy = policy
    });
    a.db.apply_remote_changes(groups[1].clone()).unwrap();

    let mut altered = groups[1].clone();
    altered[0].value = serde_json::json!("changed in transit");
    let mut batch = groups[0].clone();
    batch.extend(altered);
    let outcome = a.db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.groups.refused.len(), 1);
    assert!(outcome.groups.held.is_empty());
    assert_eq!(a.count("SELECT COUNT(*) FROM ext_notes"), 1);
}
