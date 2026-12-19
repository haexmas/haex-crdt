//! Two stores claiming one `UNIQUE` value for different rows. The newer
//! claim keeps the value and the older one is cleared on every store; a
//! store that meets the newer claim first holds it until the clear arrives.
//! The clear records the displaced value as a conflict, which travels with
//! it (spec 011, US3). A value moved between rows in two transactions
//! arrives without a clear. A `NOT NULL` column cannot be cleared, so setup
//! refuses its index.
//!
//! Other index shapes (several indexes, composite, partial, expression) are
//! in `unique_index_shapes`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::Connection;
use serde_json::{json, Value as JsonValue};

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::CONFLICTS_TABLE;
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::crdt::trigger::{CrdtSetupError, UniqueIndexReason};
use crate::db::error::DatabaseError;
use crate::{ApplyOutcome, GroupView, Hold, HoldPolicy};

pub(super) type Schema = (&'static str, &'static str);

const NULLABLE: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE, n INTEGER);",
);
const NOT_NULL: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT NOT NULL UNIQUE, n INTEGER);",
);

type Row = (String, Option<String>, Option<i64>);

fn open(schema: Schema) -> Database {
    Database::open(Fixture::with_source(source(&[schema])).config).unwrap()
}

/// The changes `db` wrote itself, to `items` and to the conflict table.
pub(super) fn own_changes(db: &Database) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(db.device_id()),
        ..ScanFilters::default()
    };
    ["items", CONFLICTS_TABLE]
        .into_iter()
        .flat_map(|table| {
            db.scan_table_for_local_changes(table, None, filters)
                .unwrap()
        })
        .collect()
}

pub(super) fn write(db: &Database, sql: &str) {
    db.write(|tx| tx.execute(sql, &[])).unwrap();
}

pub(super) fn apply(db: &Database, changes: Vec<ColumnChange>) -> ApplyOutcome {
    db.apply_remote_changes(changes).unwrap()
}

fn rows(db: &Database) -> Vec<Row> {
    db.read(|ro| {
        ro.query_map("SELECT id, slug, n FROM items ORDER BY id", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(Error::from)
    })
    .unwrap()
}

fn row(id: &str, slug: Option<&str>, n: i64) -> Row {
    (id.into(), slug.map(Into::into), Some(n))
}

/// A row of the conflict table, `displaced` parsed.
#[derive(Debug, Clone, PartialEq)]
struct ConflictRow {
    table_name: String,
    index_name: String,
    loser_pks: String,
    claim_hlc: String,
    winner_pks: String,
    displaced: JsonValue,
    resolved: Option<String>,
}

fn conflicts(db: &Database) -> Vec<ConflictRow> {
    let sql = format!(
        "SELECT table_name, index_name, loser_pks, claim_hlc, winner_pks, displaced, resolved \
         FROM {CONFLICTS_TABLE} ORDER BY loser_pks, claim_hlc"
    );
    db.read(|ro| {
        ro.query_map(&sql, [], |r| {
            Ok(ConflictRow {
                table_name: r.get(0)?,
                index_name: r.get(1)?,
                loser_pks: r.get(2)?,
                claim_hlc: r.get(3)?,
                winner_pks: r.get(4)?,
                displaced: serde_json::from_str(&r.get::<_, String>(5)?).unwrap(),
                resolved: r.get(6)?,
            })
        })
        .map_err(Error::from)
    })
    .unwrap()
}

/// The open conflict row `x` loses its slug claim `claim` to row `y`.
fn x_lost_to_y(claim: &ColumnChange) -> ConflictRow {
    ConflictRow {
        table_name: "items".into(),
        index_name: "sqlite_autoindex_items_2".into(),
        loser_pks: r#"{"id":"x"}"#.into(),
        claim_hlc: claim.hlc_timestamp.clone(),
        winner_pks: r#"{"id":"y"}"#.into(),
        displaced: json!({
            "slug": {"value": "s", "hlc": claim.hlc_timestamp, "sig": claim.sig}
        }),
        resolved: None,
    }
}

/// `a`'s claim of the slug for row `x`.
fn claim_of_x(a: &Database) -> ColumnChange {
    own_changes(a)
        .into_iter()
        .find(|c| c.column_name == "slug" && c.row_pks.contains("\"x\""))
        .unwrap()
}

/// Two stores sharing rows `x` and `y`, with slugs `x` and `y`.
fn shared(schema: Schema) -> (Database, Database) {
    let (a, b) = (open(schema), open(schema));
    write(
        &a,
        "INSERT INTO items (id, slug, n) VALUES ('x', 'x', 0), ('y', 'y', 0)",
    );
    apply(&b, own_changes(&a));
    (a, b)
}

/// `a` claims `s` for `x`, then `b` claims it for `y`: `b`'s claim is newer.
fn claim_concurrently(a: &Database, b: &Database) {
    write(a, "UPDATE items SET slug = 's', n = 1 WHERE id = 'x'");
    write(b, "UPDATE items SET slug = 's', n = 2 WHERE id = 'y'");
}

/// Three rounds of both stores applying each other's changes; returns the
/// cells each store cleared, `a`'s first.
pub(super) fn exchange(a: &Database, b: &Database) -> (usize, usize) {
    let mut cleared = (0, 0);
    for _ in 0..3 {
        let (from_a, from_b) = (own_changes(a), own_changes(b));
        cleared.0 += apply(a, from_b).report.unique_cleared;
        cleared.1 += apply(b, from_a).report.unique_cleared;
    }
    cleared
}

pub(super) fn nothing_held(stores: &[&Database]) {
    for store in stores {
        assert!(store.held_groups().unwrap().is_empty());
    }
}

/// Both claims' other columns land; only the older claim's slug is cleared.
fn newer_claim_kept() -> Vec<Row> {
    vec![row("x", None, 1), row("y", Some("s"), 2)]
}

#[test]
fn concurrent_claims_of_one_unique_value_converge_on_the_newer_claim() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);

    let cleared = exchange(&a, &b);

    assert_eq!(rows(&a), newer_claim_kept());
    assert_eq!(rows(&b), newer_claim_kept());
    assert_eq!(
        cleared,
        (0, 1),
        "only the store with the newer claim clears"
    );
    nothing_held(&[&a, &b]);
}

#[test]
fn the_newer_claim_is_held_beside_the_older_one_until_the_clear_frees_it() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);

    let outcome = apply(&a, own_changes(&b));
    assert_eq!(
        rows(&a),
        vec![row("x", Some("s"), 1), row("y", Some("y"), 0)]
    );
    assert_eq!(outcome.report.unique_cleared, 0);
    assert_eq!(a.held_groups().unwrap().len(), 1);

    let outcome = apply(&b, own_changes(&a));
    assert_eq!(
        rows(&b),
        newer_claim_kept(),
        "the store holding the newer claim clears the older one"
    );
    assert_eq!(outcome.report.unique_cleared, 1);

    let outcome = apply(&a, own_changes(&b));
    assert_eq!(rows(&a), newer_claim_kept());
    assert_eq!(outcome.report.unique_cleared, 0);
    nothing_held(&[&a]);
}

#[test]
fn a_third_store_ends_the_same_whichever_claim_it_receives_first() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);
    let (from_a, from_b) = (own_changes(&a), own_changes(&b));
    exchange(&a, &b);
    let settled: Vec<ColumnChange> = own_changes(&a).into_iter().chain(own_changes(&b)).collect();

    let a_first = open(NULLABLE);
    apply(&a_first, from_a.clone());
    apply(&a_first, from_b.clone());
    apply(&a_first, settled.clone());
    let b_first = open(NULLABLE);
    apply(&b_first, from_b);
    apply(&b_first, from_a);
    apply(&b_first, settled);

    assert_eq!(rows(&a_first), newer_claim_kept());
    assert_eq!(rows(&b_first), newer_claim_kept());
    nothing_held(&[&a_first, &b_first]);
}

#[test]
fn the_older_claim_received_again_after_the_clear_changes_nothing() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);
    let from_a = own_changes(&a);
    exchange(&a, &b);

    let recorded = conflicts(&b);
    assert_eq!(recorded.len(), 1);

    let outcome = apply(&b, from_a);

    assert_eq!(rows(&b), newer_claim_kept());
    assert_eq!(outcome.report.unique_cleared, 0);
    assert_eq!(conflicts(&b), recorded, "a replay records no conflict");
    nothing_held(&[&b]);
}

#[test]
fn a_later_clear_requeues_earlier_conflicts_with_the_clear() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);
    exchange(&a, &b);
    assert_eq!(conflicts(&b).len(), 1);

    write(&a, "UPDATE items SET slug = 't' WHERE id = 'x'");
    write(&b, "INSERT INTO items (id, slug, n) VALUES ('z', 't', 0)");
    let clear = own_changes(&a);
    assert_eq!(apply(&b, clear).report.unique_cleared, 1);

    let delivered = own_changes(&b);
    let clear_delivery = delivered
        .iter()
        .find(|change| {
            change.table_name == "items"
                && change.row_pks.contains("\"x\"")
                && change.column_name == "slug"
                && change.value.is_null()
        })
        .expect("the second clear is queued")
        .delivery_hlc()
        .to_string();
    let conflict_deliveries: HashSet<_> = delivered
        .iter()
        .filter(|change| {
            let key: JsonValue = serde_json::from_str(&change.row_pks).unwrap();
            change.table_name == CONFLICTS_TABLE
                && key["loser_pks"].as_str() == Some(r#"{"id":"x"}"#)
                && ["winner_pks", "displaced"].contains(&change.column_name.as_str())
        })
        .map(ColumnChange::delivery_hlc)
        .collect();

    assert_eq!(
        conflict_deliveries,
        HashSet::from([clear_delivery.as_str()])
    );
}

/// `b` moves the value `x` from row `x` to row `y` in two transactions;
/// `a` receives the second one first. No store clears anything: the
/// release arrives and frees the value.
#[test]
fn a_value_moved_between_rows_arrives_without_a_clear() {
    let moved = vec![row("x", Some("old"), 0), row("y", Some("x"), 0)];
    for split in [true, false] {
        let (a, b) = shared(NULLABLE);
        write(&b, "UPDATE items SET slug = 'old' WHERE id = 'x'");
        write(&b, "UPDATE items SET slug = 'x' WHERE id = 'y'");
        let (claim, release): (Vec<_>, Vec<_>) = own_changes(&b)
            .into_iter()
            .filter(|c| c.column_name == "slug")
            .partition(|c| c.row_pks.contains("\"y\""));

        let mut cleared = 0;
        if split {
            cleared += apply(&a, claim).report.unique_cleared;
            cleared += apply(&a, release).report.unique_cleared;
        } else {
            cleared += apply(&a, claim.into_iter().chain(release).collect())
                .report
                .unique_cleared;
        }

        assert_eq!(rows(&a), moved, "split delivery: {split}");
        assert_eq!(cleared, 0, "split delivery: {split}");
        assert!(conflicts(&a).is_empty(), "split delivery: {split}");
        nothing_held(&[&a]);
    }
}

/// Spec 004 held such a collision for good; spec 011 (FR-003, FR-015)
/// refuses the index at setup instead.
#[test]
fn a_not_null_unique_column_is_refused_at_setup() {
    let err = Database::open(Fixture::with_source(source(&[NOT_NULL])).config)
        .err()
        .expect("the open must fail");

    assert!(
        matches!(
            &err,
            Error::Database(DatabaseError::CrdtSetup(
                CrdtSetupError::UniqueIndexUnresolvable {
                    table_name,
                    reason: UniqueIndexReason::NotNullWithoutMerge,
                    ..
                }
            )) if table_name == "items"
        ),
        "{err:?}"
    );
}

#[test]
fn both_stores_hold_one_open_conflict_with_the_displaced_value() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);
    let claim = claim_of_x(&a);

    exchange(&a, &b);

    assert_eq!(conflicts(&a), vec![x_lost_to_y(&claim)]);
    assert_eq!(conflicts(&b), vec![x_lost_to_y(&claim)]);
    nothing_held(&[&a, &b]);
}

#[test]
fn the_clear_and_its_conflict_ship_under_one_transaction_hlc() {
    let (a, b) = shared(NULLABLE);
    claim_concurrently(&a, &b);
    apply(&b, own_changes(&a));

    let shipped = own_changes(&b);
    let clear: HashSet<&str> = shipped
        .iter()
        .filter(|c| c.table_name == "items" && c.column_name == "slug" && c.value.is_null())
        .map(ColumnChange::delivery_hlc)
        .collect();
    let conflict: HashSet<&str> = shipped
        .iter()
        .filter(|c| c.table_name == CONFLICTS_TABLE)
        .map(ColumnChange::delivery_hlc)
        .collect();

    assert!(!clear.is_empty());
    assert_eq!(clear, conflict);
}

#[test]
fn two_stores_detecting_one_collision_end_with_one_conflict() {
    let (a, b) = shared(NULLABLE);
    let c = open(NULLABLE);
    apply(&c, own_changes(&a));
    claim_concurrently(&a, &b);
    let claim = claim_of_x(&a);
    let (from_a, from_b) = (own_changes(&a), own_changes(&b));
    apply(&c, from_b);

    let cleared_by_b = apply(&b, from_a.clone()).report.unique_cleared;
    let cleared_by_c = apply(&c, from_a).report.unique_cleared;
    assert_eq!((cleared_by_b, cleared_by_c), (1, 1), "both detect it");
    apply(&b, own_changes(&c));
    apply(&c, own_changes(&b));

    assert_eq!(conflicts(&b), vec![x_lost_to_y(&claim)]);
    assert_eq!(conflicts(&c), vec![x_lost_to_y(&claim)]);
    nothing_held(&[&b, &c]);
}

/// Holds every group that writes the conflict table while `closed` is set.
pub(super) struct HoldConflicts {
    pub closed: AtomicBool,
}

impl HoldPolicy for HoldConflicts {
    fn hold(&self, _conn: &Connection, group: &GroupView<'_>) -> crate::Result<Option<Hold>> {
        let writes_conflict = group
            .changes
            .iter()
            .any(|c| c.table_name == CONFLICTS_TABLE);
        Ok((writes_conflict && self.closed.load(Ordering::SeqCst))
            .then(|| Hold::Reason("not yet".into())))
    }
}

/// FR-010: a store that holds the group carrying the clear holds the
/// conflict with it, and gets both once it releases the group.
#[test]
fn a_store_holding_the_clear_holds_its_conflict_and_releases_both() {
    let (a, b) = shared(NULLABLE);
    let gate = Arc::new(HoldConflicts {
        closed: AtomicBool::new(true),
    });
    let mut fixture = Fixture::with_source(source(&[NULLABLE]));
    fixture.config.hold_policy = gate.clone();
    let c = Database::open(fixture.config.clone()).unwrap();
    apply(&c, own_changes(&a));
    claim_concurrently(&a, &b);
    let claim = claim_of_x(&a);
    apply(&c, own_changes(&a));
    apply(&b, own_changes(&a));

    apply(&c, own_changes(&b));
    assert_eq!(
        rows(&c),
        vec![row("x", Some("s"), 1), row("y", Some("y"), 0)]
    );
    assert!(conflicts(&c).is_empty());
    assert!(!c.held_groups().unwrap().is_empty());

    gate.closed.store(false, Ordering::SeqCst);
    c.retry_held().unwrap();

    assert_eq!(rows(&c), newer_claim_kept());
    assert_eq!(conflicts(&c), vec![x_lost_to_y(&claim)]);
    nothing_held(&[&c]);
}
