//! A batch that deletes a row frees its `UNIQUE` value for the rest of the
//! batch, also for an update to a row the batch deletes as well. Such an
//! update runs before the deletes fan out, so the delete-log can keep the
//! row against an older delete; a delete of another row does not depend on
//! it and lands first.

use super::held_support::{assert_accounted, flat, store, GrowingSource, Store};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE, n INTEGER);",
);

const NOCASE: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY COLLATE NOCASE NOT NULL, a TEXT, b TEXT);",
);

fn groups(store: &Store) -> Vec<crate::ColumnChange> {
    flat(&store.groups(&["haex_deleted_rows", "items"]))
}

/// `a` gives `r2` the slug `r0` held, in one transaction with a write to
/// `r1`, after deleting `r0`; then it deletes `r2`. `b` receives the claim
/// and both deletes in one batch.
fn claim_then_delete_the_claiming_row() -> (Store, Store, Vec<crate::ColumnChange>) {
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write(
        "INSERT INTO items (id, slug, n) VALUES ('r0', 'p', 0), ('r1', NULL, 0), ('r2', NULL, 0)",
    );
    let b = store(GrowingSource::with(&[ITEMS]));
    b.db.apply_remote_changes(groups(&a)).unwrap();

    a.write("DELETE FROM items WHERE id = 'r0'");
    a.db.write(|tx| {
        tx.execute("UPDATE items SET slug = 'p' WHERE id = 'r2'", &[])?;
        tx.execute("UPDATE items SET n = 1 WHERE id = 'r1'", &[])
    })
    .unwrap();
    let claim = groups(&a);
    a.write("DELETE FROM items WHERE id = 'r2'");
    let deletes = flat(&a.groups(&["haex_deleted_rows"]));

    let batch = claim.into_iter().chain(deletes).collect();
    (a, b, batch)
}

#[test]
fn a_claim_on_a_row_the_batch_deletes_takes_a_value_another_delete_freed() {
    let (_a, b, batch) = claim_then_delete_the_claiming_row();
    let len = batch.len();

    let outcome = b.db.apply_remote_changes(batch).unwrap();

    assert_accounted(&outcome, len, 0);
    assert!(
        outcome.groups.held.is_empty(),
        "nothing waits for a value the batch frees: {:?}",
        outcome.groups.held
    );
    assert!(b.held().is_empty());
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 1);
    assert_eq!(
        b.count("SELECT n FROM items WHERE id = 'r1'"),
        1,
        "the claim's transaction lands whole"
    );
}

/// As above, but the batch also updates `r0` before deleting it, so its
/// delete fans out after the updates too and the claim still collides. Run
/// again once the batch has landed, the claim meets its own row deleted by
/// a newer delete and is shadowed instead of held.
#[test]
fn a_claim_colliding_with_a_row_the_batch_updates_and_deletes_is_not_held() {
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write("INSERT INTO items (id, slug, n) VALUES ('r0', 'p', 0), ('r2', NULL, 0)");
    let b = store(GrowingSource::with(&[ITEMS]));
    b.db.apply_remote_changes(groups(&a)).unwrap();

    a.write("UPDATE items SET n = 5 WHERE id = 'r0'");
    let update = groups(&a);
    a.write("DELETE FROM items WHERE id = 'r0'");
    a.write("UPDATE items SET slug = 'p' WHERE id = 'r2'");
    let claim = groups(&a);
    a.write("DELETE FROM items WHERE id = 'r2'");
    let deletes = flat(&a.groups(&["haex_deleted_rows"]));
    let mut batch: Vec<crate::ColumnChange> = Vec::new();
    for change in update.into_iter().chain(claim).chain(deletes) {
        if !batch.contains(&change) {
            batch.push(change);
        }
    }

    let len = batch.len();
    let outcome = b.db.apply_remote_changes(batch).unwrap();

    assert_accounted(&outcome, len, 0);
    assert!(
        outcome.groups.held.is_empty(),
        "nothing is held for rows the batch deleted: {:?}",
        outcome.groups.held
    );
    assert!(b.held().is_empty());
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 0);
}

/// One transaction deletes `r0` and gives `r1` its slug; the batch also
/// updates `r0` and deletes `r1`. Both are rows the batch updates, so their
/// deletes fan out after the updates, and the claim collides with the
/// value its own transaction releases. Run by itself, the transaction
/// deletes `r0` first.
#[test]
fn a_claim_on_a_value_its_own_transaction_releases_is_not_held() {
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write("INSERT INTO items (id, slug, n) VALUES ('r0', 'q', 0), ('r1', NULL, 0)");
    let b = store(GrowingSource::with(&[ITEMS]));
    b.db.apply_remote_changes(groups(&a)).unwrap();

    a.write("UPDATE items SET n = 5 WHERE id = 'r0'");
    let update = groups(&a);
    a.db.write(|tx| {
        tx.execute("DELETE FROM items WHERE id = 'r0'", &[])?;
        tx.execute("UPDATE items SET slug = 'q' WHERE id = 'r1'", &[])
    })
    .unwrap();
    let claim = groups(&a);
    a.write("DELETE FROM items WHERE id = 'r1'");
    let deletes = flat(&a.groups(&["haex_deleted_rows"]));
    let mut batch: Vec<crate::ColumnChange> = Vec::new();
    for change in update.into_iter().chain(claim).chain(deletes) {
        if !batch.contains(&change) {
            batch.push(change);
        }
    }
    let len = batch.len();

    let outcome = b.db.apply_remote_changes(batch).unwrap();

    assert_accounted(&outcome, len, 0);
    assert!(
        outcome.groups.held.is_empty(),
        "the claim does not wait for its own release: {:?}",
        outcome.groups.held
    );
    assert!(b.held().is_empty());
    assert_eq!(b.count("SELECT COUNT(*) FROM items"), 0);
}

/// A delete naming the row the batch updates by another spelling of its
/// key, equal under the table's collation, waits for the update like the
/// delete spelt as the update is: the update is newer than both, so the
/// row stays whole.
#[test]
fn a_delete_spelling_an_updated_row_differently_waits_for_the_update() {
    let (s, r, u) = nocase_stores(true);
    let lower = delete_spelt_lower();
    s.write("DELETE FROM items WHERE id = 'A'");
    let upper = flat(&s.groups(&["haex_deleted_rows"]));
    u.write("UPDATE items SET b = 'new' WHERE id = 'A'");
    let update = u.groups(&["items"]).pop().unwrap();

    let batch: Vec<crate::ColumnChange> = lower.into_iter().chain(upper).chain(update).collect();
    let outcome = r.db.apply_remote_changes(batch).unwrap();

    assert_eq!(
        outcome.report.skipped_delete_target_newer, 2,
        "both deletes find the updated row"
    );
    assert_eq!(r.count("SELECT COUNT(*) FROM items"), 1);
    assert_eq!(
        r.text("SELECT a FROM items WHERE id = 'A'"),
        Some("keep".into()),
        "the delete spelt `a` did not run before the update"
    );
    assert_eq!(
        r.text("SELECT b FROM items WHERE id = 'A'"),
        Some("new".into())
    );
}

/// Stores with a key column under `COLLATE NOCASE`; `s` writes `A`, which
/// `r` and `u` receive when `with_row` holds.
fn nocase_stores(with_row: bool) -> (Store, Store, Store) {
    let s = store(GrowingSource::with(&[NOCASE]));
    s.write("INSERT INTO items (id, a, b) VALUES ('A', 'keep', 'old')");
    let insert = flat(&s.groups(&["items"]));
    let r = store(GrowingSource::with(&[NOCASE]));
    if with_row {
        r.db.apply_remote_changes(insert.clone()).unwrap();
    }
    let u = store(GrowingSource::with(&[NOCASE]));
    u.db.apply_remote_changes(insert).unwrap();
    (s, r, u)
}

/// The deletes of a row `a`, never `A`, from a store of its own.
fn delete_spelt_lower() -> Vec<crate::ColumnChange> {
    let other = store(GrowingSource::with(&[NOCASE]));
    other.write("INSERT INTO items (id, a, b) VALUES ('a', 'x', 'x')");
    other.write("DELETE FROM items WHERE id = 'a'");
    flat(&other.groups(&["haex_deleted_rows"]))
}

/// With only the delete spelt `a`, the update of `A` still writes the row
/// the batch deletes, so it lands before that delete fans out.
#[test]
fn an_update_lands_before_a_delete_naming_its_row_only_by_another_spelling() {
    let (_s, r, u) = nocase_stores(true);
    let lower = delete_spelt_lower();
    u.write("UPDATE items SET b = 'new' WHERE id = 'A'");
    let update = u.groups(&["items"]).pop().unwrap();

    let batch: Vec<crate::ColumnChange> = lower.into_iter().chain(update).collect();
    let outcome = r.db.apply_remote_changes(batch).unwrap();

    assert_eq!(outcome.report.skipped_delete_target_newer, 1);
    assert_eq!(
        r.text("SELECT a FROM items WHERE id = 'A'"),
        Some("keep".into())
    );
    assert_eq!(
        r.text("SELECT b FROM items WHERE id = 'A'"),
        Some("new".into())
    );
}

/// A delete of a row this store lacks keeps its place after the updates:
/// an update spelt differently can write that row, and the delete, newer
/// than the update, then removes it.
#[test]
fn a_newer_delete_spelt_differently_removes_the_row_an_update_writes() {
    let (s, r, u) = nocase_stores(false);
    s.write("DELETE FROM items WHERE id = 'A'");
    let upper = flat(&s.groups(&["haex_deleted_rows"]));
    u.write("UPDATE items SET b = 'new' WHERE id = 'A'");
    let update = u.groups(&["items"]).pop().unwrap();
    let lower = delete_spelt_lower();

    let batch: Vec<crate::ColumnChange> = upper.into_iter().chain(update).chain(lower).collect();
    r.db.apply_remote_changes(batch).unwrap();

    assert_eq!(r.count("SELECT COUNT(*) FROM items"), 0);
}

/// As above without a delete spelt `A`: the update of `A` is no update of a
/// row the batch deletes and lands in the last phase. The delete spelt
/// `a`, of a row this store lacks, fans out after it and removes it.
#[test]
fn a_newer_delete_spelt_differently_removes_the_row_a_later_write_creates() {
    let (_s, r, u) = nocase_stores(false);
    u.write("UPDATE items SET b = 'new' WHERE id = 'A'");
    let update = u.groups(&["items"]).pop().unwrap();
    let lower = delete_spelt_lower();

    let batch: Vec<crate::ColumnChange> = update.into_iter().chain(lower).collect();
    r.db.apply_remote_changes(batch).unwrap();

    assert_eq!(r.count("SELECT COUNT(*) FROM items"), 0);
}
