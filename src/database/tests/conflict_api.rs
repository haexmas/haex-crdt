//! The conflicts an apply opens, and reading and resolving them table by
//! table (spec 011, US4): an apply lists what became open on this store,
//! detected or received; a read or resolve covers only the tables it names.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::json;

use super::held_support::{store, store_with, GrowingSource, Store};
use super::unique_conflict::HoldConflicts;
use crate::crdt::columns::CONFLICTS_TABLE;
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::db::error::DatabaseError;
use crate::{ConflictKey, DisplacedValue, Error, HoldPolicy, OpenedConflict};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE);",
);
const THINGS: (&str, &str) = (
    "0002_things",
    "CREATE TABLE things (id TEXT PRIMARY KEY NOT NULL, code TEXT UNIQUE);",
);
const BOTH: [&str; 2] = ["items", "things"];

fn source() -> Arc<GrowingSource> {
    GrowingSource::with(&[ITEMS, THINGS])
}

/// The changes `store` wrote itself, conflicts included.
fn own(store: &Store) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(store.db.device_id()),
        ..ScanFilters::default()
    };
    BOTH.into_iter()
        .chain([CONFLICTS_TABLE])
        .flat_map(|table| {
            store
                .db
                .scan_table_for_local_changes(table, None, filters)
                .unwrap()
        })
        .collect()
}

fn apply(store: &Store, changes: Vec<ColumnChange>) -> Vec<OpenedConflict> {
    store.db.apply_remote_changes(changes).unwrap().conflicts
}

/// `a` writes rows `x` and `y` in both tables and `b` and `others` receive
/// them; then `a` claims `s` for `x` and `b`, newer, for `y`, in both
/// tables.
fn claim_in_both(a: &Store, b: &Store, others: &[&Store]) {
    for (table, column) in [("items", "slug"), ("things", "code")] {
        a.write(&format!(
            "INSERT INTO {table} (id, {column}) VALUES ('x', 'x'), ('y', 'y')"
        ));
    }
    for store in [b].iter().chain(others) {
        apply(store, own(a));
    }
    a.write("UPDATE items SET slug = 's' WHERE id = 'x'");
    a.write("UPDATE things SET code = 's' WHERE id = 'x'");
    b.write("UPDATE items SET slug = 's' WHERE id = 'y'");
    b.write("UPDATE things SET code = 's' WHERE id = 'y'");
}

fn sorted(mut keys: Vec<ConflictKey>) -> Vec<ConflictKey> {
    keys.sort_by(|x, y| x.table_name.cmp(&y.table_name));
    keys
}

fn open_keys(store: &Store, tables: &[&str]) -> Vec<ConflictKey> {
    let conflicts = store.db.conflicts(tables).unwrap();
    sorted(conflicts.into_iter().map(|conflict| conflict.key).collect())
}

#[test]
fn a_read_returns_only_the_conflicts_of_the_tables_it_names() {
    let (a, b) = (store(source()), store(source()));
    claim_in_both(&a, &b, &[]);
    let claim = own(&a)
        .into_iter()
        .find(|c| c.table_name == "items" && c.row_pks.contains("\"x\""))
        .unwrap();
    apply(&b, own(&a));

    let items = b.db.conflicts(&["items"]).unwrap();

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].key.table_name, "items");
    assert_eq!(items[0].key.loser_pks, r#"{"id":"x"}"#);
    assert_eq!(items[0].winner_pks, r#"{"id":"y"}"#);
    assert_eq!(
        items[0].displaced,
        vec![DisplacedValue {
            column: "slug".into(),
            value: json!("s"),
            hlc: claim.hlc_timestamp.clone(),
            signature: claim.sig.as_ref().and_then(|s| s.as_str()).map(Into::into),
        }]
    );
    assert_eq!(b.db.conflicts(&BOTH).unwrap().len(), 2);
    assert!(b.db.conflicts(&[]).unwrap().is_empty());
}

#[test]
fn a_resolve_outside_the_named_tables_is_refused_and_changes_nothing() {
    let (a, b) = (store(source()), store(source()));
    claim_in_both(&a, &b, &[]);
    apply(&b, own(&a));
    let thing = open_keys(&b, &["things"]).remove(0);

    for tables in [&["items"][..], &[]] {
        let err = b.db.resolve_conflict(tables, &thing).unwrap_err();
        assert!(
            matches!(
                &err,
                Error::Database(DatabaseError::ConflictOutOfScope { table_name })
                    if table_name == "things"
            ),
            "{err:?}"
        );
        assert_eq!(open_keys(&b, &BOTH).len(), 2);
    }

    b.db.resolve_conflict(&BOTH, &thing).unwrap();
    assert_eq!(open_keys(&b, &BOTH).len(), 1);
    b.db.resolve_conflict(&BOTH, &thing).unwrap();
    let unknown = ConflictKey {
        claim_hlc: "unknown".into(),
        ..thing
    };
    b.db.resolve_conflict(&BOTH, &unknown).unwrap();
}

#[test]
fn a_conflict_of_a_dropped_table_is_still_read_and_resolved() {
    let source = source();
    let (a, b) = (store(source.clone()), store(source.clone()));
    claim_in_both(&a, &b, &[]);
    apply(&b, own(&a));

    source.add("0003_drop_things", "DROP TABLE things;");
    b.db.apply_migrations().unwrap();

    let thing = open_keys(&b, &["things"]).remove(0);
    b.db.resolve_conflict(&["things"], &thing).unwrap();
    assert!(open_keys(&b, &["things"]).is_empty());
    assert_eq!(open_keys(&b, &["items"]).len(), 1);
}
fn keys(opened: Vec<OpenedConflict>) -> Vec<ConflictKey> {
    sorted(opened.into_iter().map(|opened| opened.key).collect())
}

#[test]
fn the_detecting_and_the_receiving_store_both_report_what_opened() {
    let (a, b) = (store(source()), store(source()));
    claim_in_both(&a, &b, &[]);

    let detected = keys(apply(&b, own(&a)));
    let received = keys(apply(&a, own(&b)));

    let tables: Vec<&str> = detected.iter().map(|k| k.table_name.as_str()).collect();
    assert_eq!(tables, BOTH);
    assert_eq!(received, detected);
    assert_eq!(open_keys(&a, &BOTH), detected);
    assert!(apply(&a, own(&b)).is_empty(), "already open: not again");
}

#[test]
fn a_conflict_that_arrives_resolved_is_not_reported() {
    let (a, b, c) = (store(source()), store(source()), store(source()));
    claim_in_both(&a, &b, &[&c]);
    apply(&b, own(&a));
    let thing = open_keys(&b, &["things"]).remove(0);
    b.db.resolve_conflict(&["things"], &thing).unwrap();

    let opened = keys(apply(&c, own(&a).into_iter().chain(own(&b)).collect()));

    let tables: Vec<&str> = opened.iter().map(|k| k.table_name.as_str()).collect();
    assert_eq!(tables, ["items"]);
    assert_eq!(open_keys(&c, &BOTH), opened);
}

#[test]
fn a_held_group_released_by_a_retry_reports_its_conflicts() {
    let (a, b) = (store(source()), store(source()));
    let gate = Arc::new(HoldConflicts {
        closed: AtomicBool::new(true),
    });
    let policy: Arc<dyn HoldPolicy> = gate.clone();
    let c = store_with(source(), |config| config.hold_policy = policy);
    claim_in_both(&a, &b, &[&c]);
    apply(&c, own(&a));
    apply(&b, own(&a));

    assert!(apply(&c, own(&b)).is_empty());
    gate.closed.store(false, Ordering::SeqCst);
    let retried = c.db.retry_held().unwrap();

    assert_eq!(keys(retried.conflicts), open_keys(&b, &BOTH));
    assert_eq!(open_keys(&c, &BOTH).len(), 2);
}
