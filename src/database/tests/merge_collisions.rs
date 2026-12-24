//! Merges on schemas where moving a merged row or its referrers meets a
//! further rule of the table: a `UNIQUE` index over a reference, a key made
//! of two references, a local column, a generated merge identity.

use super::merge_rows::{exchange, open, query, row};
use super::unique_conflict::write;
use super::{source, Fixture};
use crate::crdt::trigger::{CrdtSetupError, UniqueIndexReason};
use crate::db::error::DatabaseError;
use crate::Database;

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
