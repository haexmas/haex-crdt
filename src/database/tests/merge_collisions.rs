//! Merges on schemas where moving a merged row or its referrers meets a
//! further rule of the table: a `UNIQUE` index over a reference, a key made
//! of two references, a local column, a generated merge identity.

use super::merge_rows::{exchange, open, own_changes, query, row, CONTACTS, NOTES};
use super::unique_conflict::write;
use super::{source, Fixture};
use crate::crdt::trigger::{CrdtSetupError, UniqueIndexReason};
use crate::db::error::DatabaseError;
use crate::Database;

const PHONES_TABLE: &str = "CREATE TABLE phones (id TEXT PRIMARY KEY NOT NULL, \
     contact_id TEXT REFERENCES contacts(id), number TEXT);";

/// Two stores, each with a contact for one address and a phone of the same
/// number: the merge makes both phones the survivor's.
fn duplicate_phones(index: &str) {
    let phones = format!("{PHONES_TABLE}\n--> statement-breakpoint\n{index}");
    let schema = [CONTACTS, ("0002_phones", phones.as_str())];
    let (first, second) = (open(&schema), open(&schema));
    for (store, id) in [(&first, "a"), (&second, "b")] {
        write(
            store,
            &format!("INSERT INTO contacts (id, email) VALUES ('{id}', 'x@example.org')"),
        );
        write(
            store,
            &format!("INSERT INTO phones (id, contact_id, number) VALUES ('p{id}', '{id}', '123')"),
        );
    }

    let applied = first.apply_remote_changes(own_changes(&second));

    assert!(applied.is_ok(), "{:?}", applied.err());
}

#[test]
fn a_reference_rewrite_colliding_on_a_merge_index_does_not_fail_the_apply() {
    duplicate_phones("CREATE UNIQUE INDEX phones_merge ON phones (contact_id, number);");
}

#[test]
fn a_reference_rewrite_colliding_on_a_nullable_index_does_not_fail_the_apply() {
    duplicate_phones("CREATE UNIQUE INDEX phones_number ON phones (contact_id, number);");
}

const GRAPH: (&str, &str) = (
    "0001_graph",
    "CREATE TABLE nodes (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);
--> statement-breakpoint
     CREATE UNIQUE INDEX nodes_name_merge ON nodes (name);
--> statement-breakpoint
     CREATE TABLE edges (from_id TEXT NOT NULL REFERENCES nodes(id), \
     to_id TEXT NOT NULL REFERENCES nodes(id), label TEXT, PRIMARY KEY (from_id, to_id));
--> statement-breakpoint
     CREATE TABLE edge_notes (id TEXT PRIMARY KEY NOT NULL, from_id TEXT, to_id TEXT, \
     FOREIGN KEY (from_id, to_id) REFERENCES edges (from_id, to_id));",
);

#[test]
fn referrers_follow_a_row_whose_key_moves_in_both_columns() {
    let (first, second) = (open(&[GRAPH]), open(&[GRAPH]));
    write(&first, "INSERT INTO nodes (id, name) VALUES ('a', 'n')");
    write(&second, "INSERT INTO nodes (id, name) VALUES ('b', 'n')");
    write(
        &second,
        "INSERT INTO edges (from_id, to_id, label) VALUES ('b', 'b', 'loop')",
    );
    write(
        &second,
        "INSERT INTO edge_notes (id, from_id, to_id) VALUES ('e', 'b', 'b')",
    );

    exchange(&[&first, &second]);

    for store in [&first, &second] {
        assert_eq!(
            query::<Option<String>>(store, "SELECT from_id, to_id FROM edges"),
            [row(&["a", "a"])]
        );
        assert_eq!(
            query::<Option<String>>(store, "SELECT from_id, to_id FROM edge_notes"),
            [row(&["a", "a"])]
        );
    }
}

const PINNED: (&str, &str) = (
    "0003_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);
--> statement-breakpoint
     CREATE UNIQUE INDEX tags_name_merge ON tags (name);
--> statement-breakpoint
     CREATE TABLE note_tags (note_id TEXT NOT NULL REFERENCES notes(id), \
     tag_id TEXT NOT NULL REFERENCES tags(id), label TEXT, \
     pinned_no_sync INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (note_id, tag_id));",
);

#[test]
fn a_row_moved_to_the_survivor_key_keeps_its_local_columns() {
    let schema = [CONTACTS, NOTES, PINNED];
    let (first, second) = (open(&schema), open(&schema));
    write(&first, "INSERT INTO tags (id, name) VALUES ('ta', 'red')");
    write(
        &second,
        "INSERT INTO notes (id, body) VALUES ('n', 'shared')",
    );
    write(&second, "INSERT INTO tags (id, name) VALUES ('tb', 'red')");
    write(
        &second,
        "INSERT INTO note_tags (note_id, tag_id, label, pinned_no_sync) \
         VALUES ('n', 'tb', 'l', 1)",
    );

    second.apply_remote_changes(own_changes(&first)).unwrap();

    assert_eq!(
        query::<String>(&second, "SELECT tag_id FROM note_tags"),
        [["ta"]]
    );
    assert_eq!(
        query::<i64>(&second, "SELECT pinned_no_sync FROM note_tags"),
        [[1]]
    );
}

/// The row the merge moves onto arrives in the same batch, holding only the
/// column's default.
#[test]
fn a_local_value_moves_onto_a_row_the_batch_itself_brought() {
    let schema = [CONTACTS, NOTES, PINNED];
    let (first, second) = (open(&schema), open(&schema));
    write(&first, "INSERT INTO tags (id, name) VALUES ('ta', 'red')");
    write(
        &second,
        "INSERT INTO notes (id, body) VALUES ('n', 'shared')",
    );
    write(&second, "INSERT INTO tags (id, name) VALUES ('tb', 'red')");
    write(
        &second,
        "INSERT INTO note_tags (note_id, tag_id, label, pinned_no_sync) \
         VALUES ('n', 'tb', 'l', 1)",
    );
    first.apply_remote_changes(own_changes(&second)).unwrap();

    second.apply_remote_changes(own_changes(&first)).unwrap();

    assert_eq!(
        query::<i64>(&second, "SELECT pinned_no_sync FROM note_tags"),
        [[1]]
    );
}

/// A generated column has no cell to claim a value with, so no rule could
/// merge or clear its collisions.
#[test]
fn a_unique_index_over_a_generated_column_is_refused_at_setup() {
    for index in [
        "people_email_merge ON people (email_norm)",
        "people_email ON people (email_norm, email)",
    ] {
        let schema = format!(
            "CREATE TABLE people (id TEXT PRIMARY KEY NOT NULL, email TEXT, \
             email_norm TEXT GENERATED ALWAYS AS (lower(email)) VIRTUAL);
--> statement-breakpoint
             CREATE UNIQUE INDEX {index};"
        );
        let schema = [("0001_people", schema.as_str())];

        let err = Database::open(Fixture::with_source(source(&schema)).config)
            .err()
            .expect("the open must fail");

        assert!(
            matches!(
                err,
                crate::Error::Database(DatabaseError::CrdtSetup(
                    CrdtSetupError::UniqueIndexUnresolvable {
                        reason: UniqueIndexReason::Expression,
                        ..
                    }
                ))
            ),
            "{index}: {err:?}"
        );
    }
}

#[test]
fn a_generated_column_outside_every_unique_index_is_accepted() {
    open(&[(
        "0001_people",
        "CREATE TABLE people (id TEXT PRIMARY KEY NOT NULL, email TEXT UNIQUE, \
         email_norm TEXT GENERATED ALWAYS AS (lower(email)) STORED);",
    )]);
}
