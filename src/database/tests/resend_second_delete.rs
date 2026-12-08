//! A row kept against a second delete ships again, also to a store that
//! received the resends of the first one (spec 003, US4, FR-018).

use super::resend_support::{rows, seeded, write, Relay, Row, NOT_NULL};

#[test]
fn a_row_kept_against_a_second_delete_reaches_the_deleting_store_again() {
    let stores = seeded(NOT_NULL, 2);
    let (x, b) = (&stores[0], &stores[1]);
    let mut relay = Relay::new(&[x, b]);
    relay.settle();

    // The first delete: `x` keeps the row and resends it.
    write(b, "DELETE FROM items WHERE id = 'a'");
    write(x, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    relay.settle();
    let kept: Vec<Row> = vec![("a".into(), Some("edited".into()), Some("b".into()))];
    assert_eq!(rows(b), kept, "`b` holds the row and is past its resends");

    // The second delete, and a later write on `x` before it hears of it.
    write(b, "DELETE FROM items WHERE id = 'a'");
    write(x, "UPDATE items SET body = 'again' WHERE id = 'a'");
    relay.settle();

    let expected: Vec<Row> = vec![("a".into(), Some("edited".into()), Some("again".into()))];
    assert_eq!(rows(x), expected);
    assert_eq!(rows(b), expected, "`b` gets the whole row back");
}

#[test]
fn a_replay_of_the_first_delete_still_queues_nothing_new() {
    let stores = seeded(NOT_NULL, 2);
    let (x, b) = (&stores[0], &stores[1]);
    write(b, "DELETE FROM items WHERE id = 'a'");
    write(x, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let delete = super::resend_support::own_changes(b, None);
    x.apply_remote_changes(delete.clone()).unwrap();
    let first = super::resend_support::own_changes(x, None);

    x.apply_remote_changes(delete).unwrap();

    assert_eq!(super::resend_support::own_changes(x, None), first);
}
