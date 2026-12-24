//! Merges on schemas where moving a merged row or its referrers meets a
//! further rule of the table: a `UNIQUE` index over a reference, a key made
//! of two references, a local column, a generated merge identity.

use super::merge_rows::open;
use super::{source, Fixture};
use crate::crdt::trigger::{CrdtSetupError, UniqueIndexReason};
use crate::db::error::DatabaseError;
use crate::Database;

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
