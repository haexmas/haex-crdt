//! A merge's reference rewrite or key move that collides on a `UNIQUE`
//! index resolves like any other collision, by the claims' clocks as they
//! were before: every store ends with the same rows and conflicts, whatever
//! it received first.

use super::merge_rows::{count, open, own_changes, query, row, CONTACTS};
use super::unique_conflict::{apply, nothing_held, write};
use super::Database;
use crate::crdt::columns::CONFLICTS_TABLE;

const PHONES: (&str, &str) = (
    "0002_phones",
    "CREATE TABLE phones (id TEXT PRIMARY KEY NOT NULL, \
     contact_id TEXT REFERENCES contacts(id), number TEXT);
--> statement-breakpoint
     CREATE UNIQUE INDEX phones_number ON phones (contact_id, number);",
);
const MERGED_PHONES: (&str, &str) = (
    "0002_phones",
    "CREATE TABLE phones (id TEXT PRIMARY KEY NOT NULL, \
     contact_id TEXT REFERENCES contacts(id), number TEXT);
--> statement-breakpoint
     CREATE UNIQUE INDEX phones_merge ON phones (contact_id, number);",
);
const TAGS: (&str, &str) = (
    "0001_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);
--> statement-breakpoint
     CREATE UNIQUE INDEX tags_name_merge ON tags (name);",
);

/// Exchanges everything three times, `first`'s changes applied first.
fn sync(first: &Database, second: &Database) {
    for _ in 0..3 {
        apply(second, own_changes(first));
        apply(first, own_changes(second));
    }
}

/// Two stores write one row each, the second after the first, and sync
/// starting at either store. Returns what both ends hold, which must not
/// depend on the direction.
fn converge(
    schema: &[(&str, &str)],
    writes: [&[&str]; 2],
    state: &[&str],
) -> Vec<Vec<Vec<Option<String>>>> {
    let mut ends = Vec::new();
    for second_first in [false, true] {
        let (a, b) = (open(schema), open(schema));
        for (store, statements) in [(&a, writes[0]), (&b, writes[1])] {
            for sql in statements {
                write(store, sql);
            }
        }
        if second_first {
            sync(&b, &a);
        } else {
            sync(&a, &b);
        }
        let held = |db: &Database| {
            state
                .iter()
                .map(|sql| query::<Option<String>>(db, sql))
                .collect::<Vec<_>>()
        };
        assert_eq!(held(&a), held(&b), "second first: {second_first}");
        nothing_held(&[&a, &b]);
        assert_eq!(count(&a, CONFLICTS_TABLE), count(&b, CONFLICTS_TABLE));
        let mut end = held(&a);
        end.push(vec![vec![Some(count(&a, CONFLICTS_TABLE).to_string())]]);
        ends.push(end);
    }
    assert_eq!(ends[0], ends[1], "the delivery order decided the outcome");
    ends.remove(0)
}

const PHONE_STATE: [&str; 2] = [
    "SELECT id FROM contacts ORDER BY id",
    "SELECT id, contact_id, number FROM phones ORDER BY id",
];

fn phones(schema: (&str, &str), ids: [&str; 2]) -> Vec<Vec<Vec<Option<String>>>> {
    let writes: Vec<Vec<String>> = ids
        .iter()
        .map(|id| {
            vec![
                format!("INSERT INTO contacts (id, email) VALUES ('{id}', 'x@example.org')"),
                format!(
                    "INSERT INTO phones (id, contact_id, number) VALUES ('p{id}', '{id}', '1')"
                ),
            ]
        })
        .collect();
    let writes: Vec<Vec<&str>> = writes
        .iter()
        .map(|w| w.iter().map(String::as_str).collect())
        .collect();
    converge(&[CONTACTS, schema], [&writes[0], &writes[1]], &PHONE_STATE)
}

#[test]
fn a_rewritten_reference_clears_the_claim_that_was_older_before_the_rewrite() {
    // The newer phone is the second store's, whichever contact survives.
    for (ids, loser, winner) in [(["a", "b"], "pa", "pb"), (["b", "a"], "pb", "pa")] {
        let end = phones(PHONES, ids);

        let mut expected = vec![
            vec![Some(loser.to_string()), None, None],
            vec![Some(winner.to_string()), Some("a".into()), Some("1".into())],
        ];
        expected.sort();
        assert_eq!(end[1], expected, "{ids:?}");
        assert_eq!(end[2], [row(&["1"])], "one conflict");
    }
}

#[test]
fn a_rewritten_reference_colliding_on_a_merge_index_merges_the_rows() {
    for ids in [["a", "b"], ["b", "a"]] {
        let end = phones(MERGED_PHONES, ids);

        assert_eq!(end[1], [row(&["pa", "a", "1"])], "{ids:?}");
        assert_eq!(end[2], [row(&["0"])]);
    }
}

fn joined_tags(index: &str) -> Vec<Vec<Vec<Option<String>>>> {
    let join = format!(
        "CREATE TABLE note_tags (note_id TEXT NOT NULL, \
         tag_id TEXT NOT NULL REFERENCES tags(id), label TEXT, PRIMARY KEY (note_id, tag_id));
--> statement-breakpoint
         CREATE UNIQUE INDEX {index} ON note_tags (tag_id, label);"
    );
    converge(
        &[TAGS, ("0002_note_tags", &join)],
        [
            &[
                "INSERT INTO tags (id, name) VALUES ('ta', 'red')",
                "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n1', 'ta', 'x')",
            ],
            &[
                "INSERT INTO tags (id, name) VALUES ('tb', 'red')",
                "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n2', 'tb', 'x')",
            ],
        ],
        &["SELECT note_id, tag_id, label FROM note_tags ORDER BY note_id"],
    )
}

#[test]
fn a_moved_key_that_collides_clears_the_older_claim() {
    let end = joined_tags("note_tags_label");

    assert_eq!(
        end[0],
        [
            vec![Some("n1".into()), Some("ta".into()), None],
            row(&["n2", "ta", "x"]),
        ]
    );
    assert_eq!(end[1], [row(&["1"])]);
}

#[test]
fn a_moved_key_that_collides_on_a_merge_index_merges_the_rows() {
    let end = joined_tags("note_tags_merge");

    assert_eq!(end[0], [row(&["n1", "ta", "x"])]);
    assert_eq!(end[1], [row(&["0"])]);
}

/// The third store holds the merged contact and its phone and hears of the
/// merge only afterwards.
#[test]
fn a_store_that_learns_of_the_merge_late_ends_like_the_others() {
    for schema in [PHONES, MERGED_PHONES] {
        let schema = [CONTACTS, schema];
        let (a, b, c) = (open(&schema), open(&schema), open(&schema));
        for (store, id) in [(&a, "a"), (&b, "b")] {
            write(
                store,
                &format!("INSERT INTO contacts (id, email) VALUES ('{id}', 'x@example.org')"),
            );
            write(
                store,
                &format!(
                    "INSERT INTO phones (id, contact_id, number) VALUES ('p{id}', '{id}', '1')"
                ),
            );
        }
        apply(&c, own_changes(&b));
        sync(&a, &b);

        for _ in 0..3 {
            apply(&c, own_changes(&a));
            apply(&c, own_changes(&b));
            apply(&a, own_changes(&c));
            apply(&b, own_changes(&c));
        }

        for sql in PHONE_STATE {
            assert_eq!(
                query::<Option<String>>(&c, sql),
                query::<Option<String>>(&a, sql)
            );
            assert_eq!(
                query::<Option<String>>(&b, sql),
                query::<Option<String>>(&a, sql)
            );
        }
        nothing_held(&[&a, &b, &c]);
    }
}

/// A check the clear would break leaves no rule: the group is held, and
/// none of the merge it set off stays behind.
#[test]
fn a_collision_no_rule_covers_holds_the_group_and_writes_nothing() {
    const CHECKED: (&str, &str) = (
        "0002_phones",
        "CREATE TABLE phones (id TEXT PRIMARY KEY NOT NULL, \
         contact_id TEXT REFERENCES contacts(id), number TEXT CHECK (number IS NOT NULL));
--> statement-breakpoint
         CREATE UNIQUE INDEX phones_number ON phones (contact_id, number);",
    );
    let schema = [CONTACTS, CHECKED];
    let (a, b) = (open(&schema), open(&schema));
    for (store, id) in [(&a, "a"), (&b, "b")] {
        store
            .write(|tx| {
                tx.execute(
                    &format!("INSERT INTO contacts (id, email) VALUES ('{id}', 'x@example.org')"),
                    &[],
                )?;
                tx.execute(
                    &format!(
                        "INSERT INTO phones (id, contact_id, number) VALUES ('p{id}', '{id}', '1')"
                    ),
                    &[],
                )
            })
            .unwrap();
    }
    let state = |db: &Database| {
        PHONE_STATE
            .iter()
            .map(|sql| query::<Option<String>>(db, sql))
            .collect::<Vec<_>>()
    };
    let before = state(&a);

    for _ in 0..2 {
        let outcome = a.apply_remote_changes(own_changes(&b));

        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(state(&a), before);
        assert!(!a.held_groups().unwrap().is_empty());
        assert_eq!(count(&a, CONFLICTS_TABLE), 0);
    }
}
