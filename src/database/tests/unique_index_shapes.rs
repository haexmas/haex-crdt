//! Collisions on `UNIQUE` indexes of other shapes than one nullable
//! column: two indexes hit by one write, a composite index whose claim
//! takes a cell the colliding group does not write, and the partial and
//! expression indexes the crate leaves to the apply policy.

use rusqlite::types::Value;

use super::super::*;
use super::unique_conflict::{apply, exchange, nothing_held, own_changes, write, Schema};
use super::{source, Fixture};
use crate::crdt::apply::ConstraintKind;
use crate::crdt::hlc::compare_hlc_strings;
use crate::HeldReason;

const TWO_INDEXES: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE, code TEXT UNIQUE);",
);
const COMPOSITE: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, a TEXT, b TEXT, UNIQUE (a, b));",
);
const COMPOSITE_REQUIRED: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT, UNIQUE (a, b));",
);
const PLAIN: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT, code TEXT);",
);
const PARTIAL: [Schema; 2] = [
    PLAIN,
    (
        "0002_items_slug",
        "CREATE UNIQUE INDEX items_slug ON items (slug) WHERE slug IS NOT NULL;",
    ),
];
const EXPRESSION: [Schema; 2] = [
    PLAIN,
    (
        "0002_items_slug",
        "CREATE UNIQUE INDEX items_slug ON items (lower(slug));",
    ),
];
const EXPLICIT_NOCASE: [Schema; 2] = [
    PLAIN,
    (
        "0002_items_slug_nocase",
        "CREATE UNIQUE INDEX items_slug_nocase ON items (slug COLLATE NOCASE);",
    ),
];
const COMPOSITE_PK: Schema = (
    "0001_items",
    "CREATE TABLE items (tenant TEXT NOT NULL, id TEXT NOT NULL, slug TEXT, PRIMARY KEY (tenant, id), UNIQUE (tenant, slug));",
);

fn open(migrations: &[Schema]) -> Database {
    Database::open(Fixture::with_source(source(migrations)).config).unwrap()
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

/// Every row as `id` followed by `columns`, ordered by `id`.
fn cells(db: &Database, columns: &str) -> Vec<Vec<Value>> {
    let sql = format!("SELECT id, {columns} FROM items ORDER BY id");
    db.read(|ro| {
        ro.query_map(&sql, [], |r| {
            (0..r.as_ref().column_count()).map(|i| r.get(i)).collect()
        })
        .map_err(Error::from)
    })
    .unwrap()
}

/// Two stores sharing rows `x` and `y`, whose two other columns hold the
/// row's own id.
fn shared(migrations: &[Schema], columns: &str) -> (Database, Database) {
    let (a, b) = (open(migrations), open(migrations));
    write(
        &a,
        &format!("INSERT INTO items (id, {columns}) VALUES ('x', 'x', 'x'), ('y', 'y', 'y')"),
    );
    apply(&b, own_changes(&a));
    (a, b)
}

#[test]
fn a_write_colliding_on_two_indexes_is_cleared_on_both() {
    let (a, b) = shared(&[TWO_INDEXES], "slug, code");
    write(&a, "UPDATE items SET slug = 's', code = 'c' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 's', code = 'c' WHERE id = 'y'");

    let cleared = exchange(&a, &b);

    let expected = vec![
        vec![text("x"), Value::Null, Value::Null],
        vec![text("y"), text("s"), text("c")],
    ];
    assert_eq!(cells(&a, "slug, code"), expected);
    assert_eq!(cells(&b, "slug, code"), expected);
    assert_eq!(cleared, (0, 2));
    nothing_held(&[&a, &b]);
}

/// `x`'s claim `(v, k)` is completed by a write to `b` newer than `y`'s
/// claim, while its write to `a` is older. A store that receives `x.b`
/// before `x.a` must still see `x`'s claim as the newer one.
#[test]
fn a_composite_claim_counts_the_stored_cell_the_group_does_not_write() {
    let (a, b) = shared(&[COMPOSITE], "a, b");
    write(&a, "UPDATE items SET a = 'v' WHERE id = 'x'");
    write(&b, "UPDATE items SET a = 'v', b = 'k' WHERE id = 'y'");
    write(&a, "UPDATE items SET b = 'k' WHERE id = 'x'");

    let from_a = own_changes(&a);
    let later_half: Vec<_> = from_a
        .iter()
        .filter(|c| c.column_name == "b")
        .cloned()
        .collect();
    let outcome = apply(&b, later_half);
    assert_eq!(outcome.report.unique_cleared, 0);
    let outcome = apply(&b, from_a);
    assert_eq!(
        outcome.report.unique_cleared, 0,
        "x's claim is the newer one: b holds it instead of clearing it"
    );

    let cleared = exchange(&a, &b);

    let expected = vec![
        vec![text("x"), text("v"), text("k")],
        vec![text("y"), Value::Null, Value::Null],
    ];
    assert_eq!(cells(&a, "a, b"), expected);
    assert_eq!(cells(&b, "a, b"), expected);
    assert_eq!(cleared, (2, 0));
    nothing_held(&[&a, &b]);
}

/// Each store keeps its own claim and holds the other's group, as before
/// the LWW rule. The claim writes every column of its row, so the group
/// that inserted the row is not held with it.
fn stays_held(migrations: &[Schema]) {
    let (a, b) = shared(migrations, "slug, code");
    write(&a, "UPDATE items SET slug = 's', code = 'a' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 's', code = 'b' WHERE id = 'y'");

    let cleared = exchange(&a, &b);

    assert_eq!(
        cells(&a, "slug"),
        vec![vec![text("x"), text("s")], vec![text("y"), text("y")]]
    );
    assert_eq!(
        cells(&b, "slug"),
        vec![vec![text("x"), text("x")], vec![text("y"), text("s")]]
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

#[test]
fn a_collision_on_a_partial_index_stays_held() {
    stays_held(&PARTIAL);
}

#[test]
fn a_collision_on_an_expression_index_stays_held() {
    stays_held(&EXPRESSION);
}

#[test]
fn an_explicit_index_collation_is_used_to_find_the_newer_claim() {
    let (a, b) = shared(&EXPLICIT_NOCASE, "slug, code");
    write(&a, "UPDATE items SET slug = 's' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 'S' WHERE id = 'y'");

    let cleared = exchange(&a, &b);

    assert_eq!(
        cells(&a, "slug"),
        vec![vec![text("x"), Value::Null], vec![text("y"), text("S")]]
    );
    assert_eq!(cells(&b, "slug"), cells(&a, "slug"));
    assert_eq!(cleared, (0, 1));
    nothing_held(&[&a, &b]);
}

#[test]
fn a_composite_collision_clears_an_unchanged_nullable_column() {
    let (a, b) = shared(&[COMPOSITE_REQUIRED], "a, b");
    write(&a, "UPDATE items SET b = 'k' WHERE id = 'x'");
    write(&b, "UPDATE items SET b = 'k' WHERE id = 'y'");
    exchange(&a, &b);
    write(&a, "UPDATE items SET a = 'v' WHERE id = 'x'");
    write(&b, "UPDATE items SET a = 'v' WHERE id = 'y'");

    let cleared = exchange(&a, &b);

    assert_eq!(
        cells(&a, "a, b"),
        vec![
            vec![text("x"), text("v"), Value::Null],
            vec![text("y"), text("v"), text("k")],
        ]
    );
    assert_eq!(cells(&b, "a, b"), cells(&a, "a, b"));
    assert_eq!(cleared, (0, 1));
    nothing_held(&[&a, &b]);
}

#[test]
fn a_new_composite_primary_key_row_contributes_its_key_to_a_unique_claim() {
    let (a, b) = (open(&[COMPOSITE_PK]), open(&[COMPOSITE_PK]));
    write(
        &a,
        "INSERT INTO items (tenant, id, slug) VALUES ('t', 'x', 'claim')",
    );
    write(
        &b,
        "INSERT INTO items (tenant, id, slug) VALUES ('t', 'y', 'claim')",
    );

    let cleared = exchange(&a, &b);

    assert_eq!(cleared, (0, 1));
    let rows = cells(&a, "tenant, id, slug");
    assert_eq!(rows, cells(&b, "tenant, id, slug"));
    assert_eq!(rows.iter().filter(|row| row[3] == text("claim")).count(), 1);
    assert_eq!(rows.iter().filter(|row| row[3] == Value::Null).count(), 1);
    nothing_held(&[&a, &b]);
}

#[test]
fn equal_unique_claim_hlcs_hold_both_rows_without_clearing_either() {
    let (a, b) = shared(&[TWO_INDEXES], "slug, code");
    write(&a, "UPDATE items SET slug = 'claim' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 'claim' WHERE id = 'y'");
    let mut a_claim = own_changes(&a)
        .into_iter()
        .find(|change| change.column_name == "slug")
        .unwrap();
    let mut b_claim = own_changes(&b)
        .into_iter()
        .find(|change| change.column_name == "slug")
        .unwrap();
    let equal_hlc = if compare_hlc_strings(&a_claim.hlc_timestamp, &b_claim.hlc_timestamp).is_gt() {
        a_claim.hlc_timestamp.clone()
    } else {
        b_claim.hlc_timestamp.clone()
    };
    a_claim.hlc_timestamp = equal_hlc.clone();
    b_claim.hlc_timestamp = equal_hlc;
    let a_claim = super::signed(a_claim);
    let b_claim = super::signed(b_claim);

    let on_a = apply(&a, vec![b_claim]);
    let on_b = apply(&b, vec![a_claim]);

    assert_eq!(on_a.report.unique_cleared, 0);
    assert_eq!(on_b.report.unique_cleared, 0);
    assert_eq!(on_a.report.held, 1);
    assert_eq!(on_b.report.held, 1);
    assert_eq!(
        cells(&a, "slug"),
        vec![vec![text("x"), text("claim")], vec![text("y"), text("y")]]
    );
    assert_eq!(
        cells(&b, "slug"),
        vec![vec![text("x"), text("x")], vec![text("y"), text("claim")]]
    );
}

#[test]
fn a_trigger_that_ignores_the_clear_aborts_instead_of_reporting_it() {
    let (a, b) = shared(&[TWO_INDEXES], "slug, code");
    write(&a, "UPDATE items SET slug = 'claim' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 'claim' WHERE id = 'y'");
    write(
        &b,
        "CREATE TRIGGER ignore_unique_clear BEFORE UPDATE OF slug ON items WHEN NEW.slug IS NULL BEGIN SELECT RAISE(IGNORE); END",
    );

    let err = b.apply_remote_changes(own_changes(&a)).unwrap_err();
    assert!(
        format!("{err:?}").contains("StatementChangedRows(0)"),
        "{err:?}"
    );
}
