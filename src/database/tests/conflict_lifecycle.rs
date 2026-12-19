//! A conflict resolved on one store stays resolved on every store, also
//! when another store detects the same collision later; a new collision of
//! the same row on the same index opens a new conflict (spec 011, US3,
//! FR-012).

use super::unique_conflict::{apply, own_changes, write, Schema};
use super::{source, Fixture};
use crate::crdt::columns::CONFLICTS_TABLE;
use crate::{ConflictKey, Database, Error};

const ITEMS: Schema = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE);",
);

fn open() -> Database {
    Database::open(Fixture::with_source(source(&[ITEMS])).config).unwrap()
}

fn open_keys(db: &Database) -> Vec<ConflictKey> {
    db.conflicts(&["items"])
        .unwrap()
        .into_iter()
        .map(|conflict| conflict.key)
        .collect()
}

/// Every conflict row, open or resolved: its claim HLC and whether it is
/// resolved.
fn all_conflicts(db: &Database) -> Vec<(String, bool)> {
    db.read(|ro| {
        ro.query_map(
            &format!(
                "SELECT claim_hlc, resolved IS NOT NULL FROM {CONFLICTS_TABLE} ORDER BY claim_hlc"
            ),
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(Error::from)
    })
    .unwrap()
}

#[test]
fn a_resolved_conflict_stays_resolved_and_a_new_collision_opens_another() {
    let (a, b, c) = (open(), open(), open());
    write(
        &a,
        "INSERT INTO items (id, slug) VALUES ('x', 'x'), ('y', 'y')",
    );
    apply(&b, own_changes(&a));
    apply(&c, own_changes(&a));
    write(&a, "UPDATE items SET slug = 's' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 's' WHERE id = 'y'");
    let (older, newer) = (own_changes(&a), own_changes(&b));
    apply(&c, newer.clone());

    // B detects the collision; A receives it and resolves it.
    apply(&b, older.clone());
    apply(&a, own_changes(&b));
    let key = open_keys(&a).remove(0);
    a.resolve_conflict(&["items"], &key).unwrap();
    apply(&b, own_changes(&a));
    assert!(open_keys(&b).is_empty());

    // C detects the same collision late and ships it to A and B.
    assert_eq!(apply(&c, older).report.unique_cleared, 1);
    assert_eq!(open_keys(&c), std::slice::from_ref(&key));
    apply(&a, own_changes(&c));
    apply(&b, own_changes(&c));
    apply(&c, own_changes(&a));

    for store in [&a, &b, &c] {
        assert!(open_keys(store).is_empty());
        assert_eq!(all_conflicts(store), [(key.claim_hlc.clone(), true)]);
    }

    // The same row loses a new claim on the same index.
    write(&a, "UPDATE items SET slug = 't' WHERE id = 'x'");
    write(&b, "UPDATE items SET slug = 't' WHERE id = 'y'");
    apply(&b, own_changes(&a));
    apply(&a, own_changes(&b));

    let reopened = open_keys(&a);
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened[0].loser_pks, key.loser_pks);
    assert_eq!(reopened[0].index_name, key.index_name);
    assert_ne!(reopened[0].claim_hlc, key.claim_hlc);
    assert_eq!(open_keys(&b), reopened);
}
