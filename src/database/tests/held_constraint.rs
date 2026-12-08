//! A group whose write fails a constraint is held, not skipped, and applied
//! once the constraint clears (spec 002, US1-4, FR-003, FR-004).

use super::held_support::{assert_accounted, flat, store, GrowingSource};
use crate::crdt::apply::ConstraintKind;
use crate::HeldReason;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, email TEXT UNIQUE, n INTEGER);",
);

#[test]
fn a_unique_value_still_taken_holds_the_group_until_it_is_released() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, email) VALUES ('x', 'mail')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(flat(&b.groups(&["items"])))
        .unwrap();
    // B moves the address from x to y, in two transactions.
    b.write("UPDATE items SET email = 'old' WHERE id = 'x'");
    b.write("INSERT INTO items (id, email) VALUES ('y', 'mail')");
    let groups = b.groups(&["items"]);
    let release = groups[groups.len() - 2].clone();
    let claim = groups[groups.len() - 1].clone();

    let held = a.db.apply_remote_changes(claim.clone()).unwrap();

    assert_eq!(
        held.groups.held[0].reason,
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::Unique
        }
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'y'"), 0);
    assert_accounted(&held, claim.len(), 0);

    let released = a.db.apply_remote_changes(release.clone()).unwrap();

    assert_eq!(released.groups.released.len(), 1);
    assert_eq!(
        a.text("SELECT email FROM items WHERE id = 'y'"),
        Some("mail".into())
    );
    assert_accounted(&released, release.len(), claim.len());
}

#[test]
fn a_check_failure_is_held_until_a_migration_relaxes_the_check() {
    let strict = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, n INTEGER CHECK (n < 10));",
    );
    let b = store(GrowingSource::with(&[(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, n INTEGER);",
    )]));
    b.write("INSERT INTO items (id, n) VALUES ('a', 42)");
    let source = GrowingSource::with(&[strict]);
    let a = store(source.clone());

    let outcome =
        a.db.apply_remote_changes(flat(&b.groups(&["items"])))
            .unwrap();
    assert_eq!(
        outcome.groups.held[0].reason,
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::Check
        }
    );

    source.add(
        "0002_relax",
        "CREATE TABLE __new_items (id TEXT PRIMARY KEY NOT NULL, n INTEGER);
--> statement-breakpoint
INSERT INTO __new_items (id, n) SELECT id, n FROM items;
--> statement-breakpoint
DROP TABLE items;
--> statement-breakpoint
ALTER TABLE __new_items RENAME TO items;",
    );
    a.db.apply_migrations().unwrap();

    assert_eq!(a.count("SELECT n FROM items WHERE id = 'a'"), 42);
    assert!(a.held().is_empty());
}

#[test]
fn the_other_rows_of_a_held_group_are_not_written_and_other_groups_apply() {
    let b = store(GrowingSource::with(&[ITEMS]));
    b.write("INSERT INTO items (id, email) VALUES ('x', 'mail')");
    let a = store(GrowingSource::with(&[ITEMS]));
    a.write("INSERT INTO items (id, email) VALUES ('local', 'taken')");
    // One transaction claims a taken address and adds a free row; another
    // transaction is independent.
    b.db.write(|tx| {
        tx.execute("INSERT INTO items (id, email) VALUES ('c', 'taken')", &[])?;
        tx.execute("INSERT INTO items (id, email) VALUES ('d', 'free')", &[])
    })
    .unwrap();
    let groups = b.groups(&["items"]);

    let outcome = a.db.apply_remote_changes(flat(&groups)).unwrap();

    assert_eq!(outcome.groups.held.len(), 1);
    assert_eq!(
        a.count("SELECT COUNT(*) FROM items WHERE id IN ('c', 'd')"),
        0
    );
    assert_eq!(a.count("SELECT COUNT(*) FROM items WHERE id = 'x'"), 1);
    assert_accounted(&outcome, flat(&groups).len(), 0);
}
