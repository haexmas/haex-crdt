//! Collision order, replay and convergence for spec 012.

use super::merge_rows::{
    contacts, exchange, merge_deletes, open, own_changes, query, row, CONTACTS,
};
use super::unique_conflict::{apply, nothing_held, write};

#[test]
fn an_assignment_before_its_release_keeps_both_established_contacts() {
    let source = open(&[CONTACTS]);
    let release = open(&[CONTACTS]);
    let assignment = open(&[CONTACTS]);
    let peer = open(&[CONTACTS]);
    write(
        &source,
        "INSERT INTO contacts (id,email,name) VALUES ('a','x','Alice'),('b','y','Bob')",
    );
    for store in [&release, &assignment, &peer] {
        apply(store, own_changes(&source));
    }
    write(&release, "UPDATE contacts SET email='z' WHERE id='a'");
    apply(&assignment, own_changes(&release));
    write(&assignment, "UPDATE contacts SET email='x' WHERE id='b'");
    for _ in 0..2 {
        let early = apply(&peer, own_changes(&assignment));
        assert_eq!(early.report.merged, 0);
        assert_eq!(early.groups.held.len(), 1);
    }
    apply(&peer, own_changes(&release));
    apply(&source, own_changes(&release));
    apply(&source, own_changes(&assignment));
    exchange(&[&peer, &source, &release, &assignment]);
    for store in [&peer, &source, &release, &assignment] {
        assert_eq!(
            contacts(store),
            [row(&["a", "z", "Alice"]), row(&["b", "x", "Bob"])]
        );
        assert!(merge_deletes(store).is_empty());
        nothing_held(&[store]);
    }
}

#[test]
fn a_slug_lost_during_a_merge_remains_recoverable_on_the_survivor() {
    let schema = [(
        "0001_people",
        "CREATE TABLE people (id TEXT PRIMARY KEY NOT NULL, email TEXT NOT NULL, slug TEXT);
--> statement-breakpoint
CREATE UNIQUE INDEX email_merge ON people(email);
--> statement-breakpoint
CREATE UNIQUE INDEX by_slug ON people(slug);",
    )];
    let (a, b) = (open(&schema), open(&schema));
    write(
        &a,
        "INSERT INTO people (id,email,slug) VALUES ('a','x','old')",
    );
    write(
        &b,
        "INSERT INTO people (id,email,slug) VALUES ('b','x','dup')",
    );
    write(
        &a,
        "INSERT INTO people (id,email,slug) VALUES ('c','z','dup')",
    );
    let first = own_changes(&a);
    let second = own_changes(&b);
    apply(&a, second);
    apply(&b, first);
    exchange(&[&a, &b]);
    for db in [&a, &b] {
        let conflicts = query::<String>(
            db,
            "SELECT loser_pks, winner_pks, json_extract(displaced,'$.slug.value') \
             FROM haex_conflicts",
        );
        assert_eq!(conflicts, [vec![r#"{"id":"a"}"#, r#"{"id":"c"}"#, "dup"]]);
        assert_eq!(
            query::<String>(db, "SELECT id,coalesce(slug,'-') FROM people ORDER BY id"),
            [vec!["a", "-"], vec!["c", "dup"]]
        );
    }
    nothing_held(&[&a, &b]);
}

#[test]
fn opposite_winners_on_two_unique_indexes_keep_both_displaced_claims() {
    let schema = [(
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE, code TEXT UNIQUE);",
    )];
    let (a, b) = (open(&schema), open(&schema));
    write(
        &a,
        "INSERT INTO items (id,slug,code) VALUES ('x','s','starting')",
    );
    write(&b, "INSERT INTO items (id,slug,code) VALUES ('y','s','c')");
    write(&a, "UPDATE items SET code='c' WHERE id='x'");
    let first = own_changes(&a);
    let second = own_changes(&b);
    apply(&a, second);
    apply(&b, first);
    exchange(&[&a, &b]);
    for db in [&a, &b] {
        assert_eq!(
            query::<String>(
                db,
                "SELECT id,coalesce(slug,'-'),coalesce(code,'-') FROM items ORDER BY id"
            ),
            [vec!["x", "-", "c"], vec!["y", "s", "-"]]
        );
        let conflicts = query::<String>(
            db,
            "SELECT loser_pks, coalesce(json_extract(displaced,'$.slug.value'), \
             json_extract(displaced,'$.code.value')) FROM haex_conflicts ORDER BY loser_pks",
        );
        assert_eq!(
            conflicts,
            [vec![r#"{"id":"x"}"#, "s"], vec![r#"{"id":"y"}"#, "c"]]
        );
    }
    nothing_held(&[&a, &b]);
}

#[test]
fn a_failed_crossed_clear_keeps_the_other_claim_and_records_no_conflicts() {
    let schema = [("0001_items", "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, slug TEXT UNIQUE, code TEXT UNIQUE, CHECK (slug IS NOT NULL OR id <> 'x'));")];
    let (a, b) = (open(&schema), open(&schema));
    write(
        &a,
        "INSERT INTO items (id,slug,code) VALUES ('x','s','starting')",
    );
    write(&b, "INSERT INTO items (id,slug,code) VALUES ('y','s','c')");
    write(&a, "UPDATE items SET code='c' WHERE id='x'");
    let first = own_changes(&a);
    let second = own_changes(&b);
    assert!(!apply(&a, second).groups.held.is_empty());
    assert!(!apply(&b, first).groups.held.is_empty());
    for (db, id) in [(&a, "x"), (&b, "y")] {
        assert_eq!(
            query::<String>(db, "SELECT id,slug,code FROM items"),
            [vec![id, "s", "c"]]
        );
        assert_eq!(super::merge_rows::count(db, "haex_conflicts"), 0);
    }
}
