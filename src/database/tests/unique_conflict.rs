//! Two stores claiming one `UNIQUE` value for different rows. The newer
//! claim keeps the value and the older one is cleared on every store; a
//! store that meets the newer claim first holds it until the clear arrives.
//! A value moved between rows in two transactions arrives without a clear.
//! A `NOT NULL` column cannot be cleared, so its collision stays held.
//!
//! Other index shapes (several indexes, composite, partial, expression) are
//! in `unique_index_shapes`.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::apply::ConstraintKind;
use crate::crdt::scanner::{ColumnChange, ScanFilters};
use crate::ApplyOutcome;
use crate::HeldReason;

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

pub(super) fn own_changes(db: &Database) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(db.device_id()),
        ..ScanFilters::default()
    };
    db.scan_table_for_local_changes("items", None, filters)
        .unwrap()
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

    let outcome = apply(&b, from_a);

    assert_eq!(rows(&b), newer_claim_kept());
    assert_eq!(outcome.report.unique_cleared, 0);
    nothing_held(&[&b]);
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
        nothing_held(&[&a]);
    }
}

#[test]
fn a_collision_on_a_not_null_unique_column_stays_held() {
    let (a, b) = shared(NOT_NULL);
    claim_concurrently(&a, &b);

    let cleared = exchange(&a, &b);

    assert_eq!(
        rows(&a),
        vec![row("x", Some("s"), 1), row("y", Some("y"), 0)]
    );
    assert_eq!(
        rows(&b),
        vec![row("x", Some("x"), 0), row("y", Some("s"), 2)]
    );
    assert_eq!(cleared, (0, 0));
    for store in [&a, &b] {
        let held = store.held_groups().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(
            held[0].reason,
            HeldReason::Constraint {
                table: "items".into(),
                kind: ConstraintKind::Unique,
            }
        );
    }
}
