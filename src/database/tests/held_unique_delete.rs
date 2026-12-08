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
