//! What refers to a merged row follows it to the survivor (spec 011, US2):
//! a join row keyed by the merged row moves to the survivor's key and merges
//! with a row already there, a chain of merges ends in the last survivor,
//! a row a store that still held the merged row wrote against it points at
//! the survivor, and a two-column foreign key is rewritten in both columns.

use super::merge_rows::{exchange, merge_deletes, open, own_changes, query, CONTACTS, NOTES};
use super::unique_conflict::{apply, nothing_held, write};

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

const ALTERNATE_KEY: (&str, &str) = (
    "0001_alternate_key",
    "CREATE TABLE people (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL, alias TEXT);
--> statement-breakpoint
     CREATE UNIQUE INDEX people_email_merge ON people (email);
--> statement-breakpoint
     CREATE UNIQUE INDEX people_alias_unique ON people (alias);
--> statement-breakpoint
     CREATE TABLE cards (id TEXT PRIMARY KEY NOT NULL, alias TEXT REFERENCES people(alias));",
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
        assert_eq!(
            strings(
                store,
                "SELECT row_pks, merged_into FROM haex_deleted_rows \
                 WHERE table_name = 'note_tags'"
            ),
            [row(&[
                r#"{"note_id":"n","tag_id":"tb"}"#,
                r#"{"note_id":"n","tag_id":"ta"}"#
            ])],
            "the row at the old key is merged away in turn"
        );
    }
    nothing_held(&[&first, &second]);
}

#[test]
fn references_to_alternate_unique_parent_keys_follow_the_survivor() {
    let (first, second) = (open(&[ALTERNATE_KEY]), open(&[ALTERNATE_KEY]));
    write(
        &first,
        "INSERT INTO people (id, email, alias) VALUES ('a', 'a@example.org', 'blue')",
    );
    write(
        &second,
        "INSERT INTO people (id, email, alias) VALUES ('b', 'b@example.org', 'red')",
    );
    write(&second, "INSERT INTO cards (id, alias) VALUES ('c', 'red')");
    write(&first, "UPDATE people SET alias = 'green' WHERE id = 'a'");

    write(
        &first,
        "UPDATE people SET email = 'same@example.org' WHERE id = 'a'",
    );
    write(
        &second,
        "UPDATE people SET email = 'same@example.org' WHERE id = 'b'",
    );
    apply(&first, own_changes(&second));
    apply(&second, own_changes(&first));

    for store in [&first, &second] {
        assert_eq!(
            strings(store, "SELECT id, alias FROM people"),
            [row(&["a", "green"])]
        );
        assert_eq!(
            strings(store, "SELECT id, alias FROM cards"),
            [row(&["c", "green"])]
        );
    }
    nothing_held(&[&first, &second]);
}

#[test]
fn a_join_row_moved_onto_a_key_deleted_later_stays_deleted() {
    let (first, second) = (
        open(&[CONTACTS, NOTES, TAGS]),
        open(&[CONTACTS, NOTES, TAGS]),
    );
    write(
        &first,
        "INSERT INTO notes (id, body) VALUES ('n', 'shared')",
    );
    apply(&second, own_changes(&first));
    write(&second, "INSERT INTO tags (id, name) VALUES ('tb', 'red')");
    write(
        &second,
        "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 'tb', 'second')",
    );
    write(&first, "INSERT INTO tags (id, name) VALUES ('ta', 'red')");
    write(
        &first,
        "INSERT INTO note_tags (note_id, tag_id, label) VALUES ('n', 'ta', 'first')",
    );
    // Newer than the join row the merge moves onto this key.
    write(&first, "DELETE FROM note_tags WHERE tag_id = 'ta'");

    apply(&second, own_changes(&first));

    assert_eq!(
        strings(&second, "SELECT note_id, tag_id FROM note_tags"),
        Vec::<Vec<Option<String>>>::new()
    );
    exchange(&[&first, &second]);

    for store in [&first, &second] {
        assert_eq!(
            strings(store, "SELECT note_id, tag_id FROM note_tags"),
            Vec::<Vec<Option<String>>>::new()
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
    // Made by a store that still holds `c` and has heard of no merge,
    // delivered last.
    write(s2, "UPDATE contacts SET name = 'late' WHERE id = 'c'");
    let late: Vec<_> = own_changes(s2)
        .into_iter()
        .filter(|change| !before_merges.contains(change))
        .collect();

    apply(s1, before_merges);
    // `c` merged into `b` on the first store; `b` now meets `a`.
    exchange(&[s1, s3]);
    apply(s3, late);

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
        let mut deletes = merge_deletes(store);
        deletes.dedup();
        assert_eq!(
            deletes,
            [
                [r#"{"id":"b"}"#, r#"{"id":"a"}"#],
                [r#"{"id":"c"}"#, r#"{"id":"b"}"#]
            ],
            "every store that held both rows of a merge logs its delete"
        );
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

#[test]
fn a_note_received_with_an_unseen_loser_moves_in_the_same_apply() {
    let (a, b) = super::merge_rows::two_contacts();
    apply(&a, own_changes(&b));
    assert_eq!(
        super::merge_rows::notes(&a),
        [row(&["na", "a"]), row(&["nb", "a"])]
    );
}

#[test]
fn an_incoming_survivor_keeps_the_stored_losers_original_alias_for_cards() {
    let (a, b) = (open(&[ALTERNATE_KEY]), open(&[ALTERNATE_KEY]));
    write(
        &b,
        "INSERT INTO people (id,email,alias) VALUES ('b','x','red')",
    );
    write(&b, "INSERT INTO cards (id,alias) VALUES ('c','red')");
    write(
        &a,
        "INSERT INTO people (id,email,alias) VALUES ('a','x','blue')",
    );
    apply(&b, own_changes(&a));
    assert_eq!(
        strings(
            &b,
            "SELECT cards.id, people.id FROM cards JOIN people USING(alias)"
        ),
        [row(&["c", "a"])]
    );
}

#[test]
fn cards_using_the_survivors_previous_alias_still_find_the_parent() {
    let (a, b) = (open(&[ALTERNATE_KEY]), open(&[ALTERNATE_KEY]));
    write(
        &a,
        "INSERT INTO people (id,email,alias) VALUES ('a','x','blue')",
    );
    write(&a, "INSERT INTO cards (id,alias) VALUES ('ca','blue')");
    write(
        &b,
        "INSERT INTO people (id,email,alias) VALUES ('b','x','red')",
    );
    write(&b, "INSERT INTO cards (id,alias) VALUES ('cb','red')");
    let first = own_changes(&a);
    let second = own_changes(&b);
    apply(&a, second);
    apply(&b, first);
    for db in [&a, &b] {
        assert_eq!(
            strings(
                db,
                "SELECT cards.id, people.id FROM cards JOIN people USING(alias) ORDER BY cards.id"
            ),
            [row(&["ca", "a"]), row(&["cb", "a"])]
        );
    }
}
