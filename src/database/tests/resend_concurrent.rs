//! A third store edits another column of the row while it is deleted on
//! one store and edited on another: the resent original loses to the third
//! store's newer edit everywhere (spec 003, User Story 4 independent test;
//! T047).

use super::resend_support::{rows, seeded, write, Relay, Row, NOT_NULL, NULLABLE};

fn third_edit_wins(schema: (&str, &str)) {
    let stores = seeded(schema, 3);
    let (a, b, c) = (&stores[0], &stores[1], &stores[2]);
    write(a, "DELETE FROM items WHERE id = 'a'");
    // Between the original `body` and `b`'s update.
    write(c, "UPDATE items SET body = 'from c' WHERE id = 'a'");
    write(b, "UPDATE items SET title = 'edited' WHERE id = 'a'");

    Relay::new(&[a, b, c]).settle();

    let expected: Vec<Row> = vec![("a".into(), Some("edited".into()), Some("from c".into()))];
    for store in [a, b, c] {
        assert_eq!(rows(store), expected);
    }
}

#[test]
fn a_third_stores_edit_wins_over_the_resent_original() {
    third_edit_wins(NULLABLE);
}

#[test]
fn a_third_stores_edit_wins_with_not_null_columns() {
    third_edit_wins(NOT_NULL);
}
