//! Late changes to a merged row (spec 011, US2): they follow the delete
//! and resurrection rules of the merge's delete. A store that changed the
//! merged row before it learned of the merge merges it itself, a change
//! newer than the delete brings the row back to merge again, and a row
//! created under the merged key afterwards is a new row.

use super::merge_rows::{
    contacts, exchange, notes, open, own_changes, row, two_contacts, CONTACTS, NOTES,
};
use super::unique_conflict::{apply, nothing_held, write};

#[test]
fn a_store_that_edited_the_merged_row_and_added_a_note_ends_with_both_on_the_survivor() {
    let (first, second) = two_contacts();
    let third = open(&[CONTACTS, NOTES]);
    apply(&third, own_changes(&second));
    // Unaware of `a`, the third store edits `b` and adds a note to it.
    write(&third, "UPDATE contacts SET name = 'Cy' WHERE id = 'b'");
    write(
        &third,
        "INSERT INTO notes (id, contact_id) VALUES ('nc', 'b')",
    );
    exchange(&[&first, &second]);

    exchange(&[&first, &second, &third]);

    for store in [&first, &second, &third] {
        assert_eq!(contacts(store), [row(&["a", "x@example.org", "Cy"])]);
        assert_eq!(
            notes(store),
            [row(&["na", "a"]), row(&["nb", "a"]), row(&["nc", "a"])]
        );
    }
    nothing_held(&[&first, &second, &third]);
}

#[test]
fn a_row_created_under_the_merged_key_after_the_merge_exists_on_every_store() {
    let (first, second) = two_contacts();
    exchange(&[&first, &second]);

    write(
        &first,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'y@example.org', 'New')",
    );
    let merged = exchange(&[&first, &second]);

    assert_eq!(merged, [0, 0]);
    for store in [&first, &second] {
        assert_eq!(
            contacts(store),
            [
                row(&["a", "x@example.org", "Bob"]),
                row(&["b", "y@example.org", "New"])
            ]
        );
    }
    nothing_held(&[&first, &second]);
}

#[test]
fn a_late_edit_newer_than_the_merges_delete_brings_the_row_back_to_merge_again() {
    let (first, second) = two_contacts();
    let third = open(&[CONTACTS, NOTES]);
    apply(&third, own_changes(&second));
    exchange(&[&first, &second]);
    // Newer than the merge's delete, made where `b` is still whole.
    write(&third, "UPDATE contacts SET name = 'Late' WHERE id = 'b'");

    exchange(&[&first, &second, &third]);

    for store in [&first, &second, &third] {
        assert_eq!(contacts(store), [row(&["a", "x@example.org", "Late"])]);
        assert_eq!(notes(store), [row(&["na", "a"]), row(&["nb", "a"])]);
    }
    nothing_held(&[&first, &second, &third]);
}

#[test]
fn a_store_whose_copy_never_collided_points_its_own_references_at_the_survivor() {
    let stores = [
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
        open(&[CONTACTS, NOTES]),
    ];
    let [origin, merging, second, holder] = &stores;
    write(
        second,
        "INSERT INTO contacts (id, email, name) VALUES ('b', 'y@example.org', 'Bob')",
    );
    write(
        origin,
        "INSERT INTO contacts (id, email, name) VALUES ('a', 'x@example.org', 'Ann')",
    );
    for store in [merging, holder] {
        apply(store, own_changes(origin));
    }
    // Only the holder has seen both distinct identities. The merging
    // store first sees b as a duplicate, not as a possible transfer.
    apply(holder, own_changes(second));
    write(
        holder,
        "INSERT INTO notes (id, contact_id) VALUES ('nh', 'b')",
    );
    // `b` takes `a`'s email where the holder does not see it.
    write(
        second,
        "UPDATE contacts SET email = 'x@example.org' WHERE id = 'b'",
    );
    apply(merging, own_changes(second));

    apply(holder, own_changes(merging));

    assert_eq!(contacts(holder), [row(&["a", "x@example.org", "Ann"])]);
    assert_eq!(notes(holder), [row(&["nh", "a"])]);
    nothing_held(&[holder]);
}
