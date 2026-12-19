//! What refers to a merged row follows it to the survivor (spec 011, US2):
//! a join row keyed by the merged row moves to the survivor's key and merges
//! with a row already there, a chain of merges ends in the last survivor,
//! a row written later against the merged row points at the survivor, and a
//! two-column foreign key is rewritten in both columns.

use super::merge_rows::{count, exchange, open, own_changes, query, CONTACTS, NOTES};
use super::unique_conflict::{apply, nothing_held, write};
use crate::crdt::columns::MERGED_ROWS_TABLE;

const TAGS: (&str, &str) = (
    "0003_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);
--> statement-breakpoint
     CREATE UNIQUE INDEX tags_name_merge ON tags (name);
--> statement-breakpoint
     CREATE TABLE note_tags (note_id TEXT NOT NULL REFERENCES notes(id), \
     tag_id TEXT NOT NULL REFERENCES tags(id), label TEXT, PRIMARY KEY (note_id, tag_id));",
);

const PEOPLE: (&str, &str) = (
    "0001_people",
    "CREATE TABLE people (org TEXT NOT NULL, num TEXT NOT NULL, email TEXT NOT NULL, \
     name TEXT, PRIMARY KEY (org, num));
--> statement-breakpoint
     CREATE UNIQUE INDEX people_email_merge ON people (email);
--> statement-breakpoint
     CREATE TABLE cards (id TEXT PRIMARY KEY NOT NULL, org TEXT, num TEXT, \
     FOREIGN KEY (org, num) REFERENCES people (org, num));",
);

fn strings(db: &crate::Database, sql: &str) -> Vec<Vec<Option<String>>> {
    query(db, sql)
}

fn row(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|v| Some(v.to_string())).collect()
}

#[test]
fn a_join_row_moves_to_the_survivor_key_and_merges_with_the_row_there() {
    let (first, second) = (
        open(&[CONTACTS, NOTES, TAGS]),
        open(&[CONTACTS, NOTES, TAGS]),
    );
    write(
        &first,
        "INSERT INTO notes (id, body) VALUES ('n', 'shared')",
    );
    apply(&second, own_changes(&first));
    write(&first, "INSERT INTO tags (id, name) VALUES ('ta', 'red')");
    write(
        &first,
        "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 'ta', 'first')",
    );
    write(&second, "INSERT INTO tags (id, name) VALUES ('tb', 'red')");
    write(
        &second,
        "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 'tb', 'second')",
    );

    exchange(&[&first, &second]);

    for store in [&first, &second] {
        assert_eq!(
            strings(store, "SELECT id, name FROM tags"),
            [row(&["ta", "red"])]
        );
        assert_eq!(
            strings(store, "SELECT note_id, tag_id, label FROM note_tags"),
            [row(&["n", "ta", "second"])],
            "one join row under the survivor's key, with the newer label"
        );
    }
    nothing_held(&[&first, &second]);
}

#[test]
fn a_chain_of_merges_ends_in_the_last_survivor() {
    let stores = [
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
    ];
    let [s1, s2, s3] = &stores;
    write(
        s1,
        "INSERT INTO contacts (id, email) VALUES ('b', 'one@example.org')",
    );
    write(
        s2,
        "INSERT INTO contacts (id, email) VALUES ('c', 'one@example.org')",
    );
    write(s2, "INSERT INTO notes (id, contact_id) VALUES ('nc', 'c')");
    let before_merges = own_changes(s2);
    // Newer than `c`'s phone, so `b` keeps it when `c` merges into it.
    write(s1, "UPDATE contacts SET phone = '1' WHERE id = 'b'");
    write(
        s3,
        "INSERT INTO contacts (id, email, phone) VALUES ('a', 'two@example.org', '1')",
    );
    // Made by a store that has heard of no merge, delivered last.
    write(s2, "UPDATE contacts SET name = 'late' WHERE id = 'c'");
    let late: Vec<_> = own_changes(s2)
        .into_iter()
        .filter(|change| !before_merges.contains(change))
        .collect();

    apply(s1, before_merges);
    // `c` merged into `b` on the first store; `b` now meets `a`.
    exchange(&[s1, s3]);
    apply(s3, late);

    assert_eq!(
        strings(s3, "SELECT id, name FROM contacts"),
        [row(&["a", "late"])]
    );
    exchange(&[s1, s2, s3]);
    for store in &stores {
        assert_eq!(
            strings(store, "SELECT id, name FROM contacts"),
            [row(&["a", "late"])]
        );
        assert_eq!(
            strings(store, "SELECT id, contact_id FROM notes"),
            [row(&["nc", "a"])]
        );
        assert_eq!(count(store, MERGED_ROWS_TABLE), 2);
    }
    nothing_held(&[s1, s2, s3]);
}

#[test]
fn a_row_written_later_against_the_merged_row_points_at_the_survivor() {
    let stores = [
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
    ];
    let [s1, s2, s3] = &stores;
    write(
        s1,
        "INSERT INTO contacts (id, email) VALUES ('a', 'one@example.org')",
    );
    write(
        s2,
        "INSERT INTO contacts (id, email) VALUES ('b', 'one@example.org')",
    );
    apply(s3, own_changes(s2));
    // Made by a store that has heard of no merge, delivered after it.
    write(s3, "INSERT INTO notes (id, contact_id) VALUES ('n', 'b')");

    exchange(&[s1, s2]);
    apply(s1, own_changes(s3));

    assert_eq!(
        strings(s1, "SELECT id, contact_id FROM notes"),
        [row(&["n", "a"])]
    );
    exchange(&[s1, s2, s3]);
    for store in &stores {
        assert_eq!(strings(store, "SELECT id FROM contacts"), [row(&["a"])]);
        assert_eq!(
            strings(store, "SELECT id, contact_id FROM notes"),
            [row(&["n", "a"])]
        );
    }
    nothing_held(&[s1, s2, s3]);
}

#[test]
fn a_two_column_foreign_key_is_rewritten_in_both_columns() {
    let (first, second) = (open(&[PEOPLE]), open(&[PEOPLE]));
    write(
        &first,
        "INSERT INTO people (org, num, email, name) VALUES ('o1', '1', 'p@example.org', 'P')",
    );
    write(
        &second,
        "INSERT INTO people (org, num, email, name) VALUES ('o2', '2', 'p@example.org', 'Q')",
    );
    write(
        &second,
        "INSERT INTO cards (id, org, num) VALUES ('card', 'o2', '2')",
    );

    exchange(&[&first, &second]);

    for store in [&first, &second] {
        assert_eq!(
            strings(store, "SELECT org, num, name FROM people"),
            [row(&["o1", "1", "Q"])]
        );
        assert_eq!(
            strings(store, "SELECT id, org, num FROM cards"),
            [row(&["card", "o1", "1"])]
        );
    }
    nothing_held(&[&first, &second]);
}
