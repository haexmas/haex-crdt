use rusqlite::Connection;
use serde_json::{json, Map};

use super::{last_survivor, Survivor};
use crate::crdt::columns::{DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN, MERGED_INTO_COLUMN};

fn fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL);
         CREATE TABLE {DELETED_ROWS_TABLE} (
             table_name TEXT NOT NULL,
             row_pks TEXT NOT NULL,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {MERGED_INTO_COLUMN} TEXT
         );
         INSERT INTO items VALUES ('k000');"
    ))
    .unwrap();
    conn
}

fn key(id: &str) -> String {
    json!({"id": id}).to_string()
}

#[test]
fn follows_a_valid_merge_chain_longer_than_sixty_four_rows() {
    let mut conn = fixture();
    for i in 1..=70 {
        conn.execute(
            &format!(
                "INSERT INTO {DELETED_ROWS_TABLE} \
                 (table_name, row_pks, {HLC_TIMESTAMP_COLUMN}, {MERGED_INTO_COLUMN}) \
                 VALUES ('items', ?1, '1/node', ?2)"
            ),
            (key(&format!("k{i:03}")), key(&format!("k{:03}", i - 1))),
        )
        .unwrap();
    }
    let tx = conn.transaction().unwrap();

    let Survivor::Present(found) = last_survivor(&tx, "items", &key("k070")).unwrap() else {
        panic!("the terminal survivor must be found")
    };
    assert_eq!(found, Map::from_iter([("id".into(), json!("k000"))]));
}

#[test]
fn rejects_a_cycle_in_merge_delete_history() {
    let mut conn = fixture();
    for (from, to) in [("k001", "k002"), ("k002", "k001")] {
        conn.execute(
            &format!(
                "INSERT INTO {DELETED_ROWS_TABLE} \
                 (table_name, row_pks, {HLC_TIMESTAMP_COLUMN}, {MERGED_INTO_COLUMN}) \
                 VALUES ('items', ?1, '1/node', ?2)"
            ),
            (key(from), key(to)),
        )
        .unwrap();
    }
    let tx = conn.transaction().unwrap();

    assert!(last_survivor(&tx, "items", &key("k001")).is_err());
}

#[test]
fn the_newest_delete_of_a_merged_row_is_chosen_in_hlc_order() {
    let mut conn = fixture();
    // Node ids are hex without leading zeros: `10` is newer than `f`.
    for (hlc, merged_into) in [("5/f", Some(key("k000"))), ("5/10", None)] {
        conn.execute(
            &format!(
                "INSERT INTO {DELETED_ROWS_TABLE} \
                 (table_name, row_pks, {HLC_TIMESTAMP_COLUMN}, {MERGED_INTO_COLUMN}) \
                 VALUES ('items', ?1, ?2, ?3)"
            ),
            (key("k001"), hlc, merged_into),
        )
        .unwrap();
    }
    let tx = conn.transaction().unwrap();

    assert!(matches!(
        last_survivor(&tx, "items", &key("k001")).unwrap(),
        Survivor::Deleted
    ));
}

#[test]
fn a_survivor_key_that_names_no_whole_key_is_unusable() {
    let mut conn = fixture();
    let tx = conn.transaction().unwrap();

    for survivor in [
        json!({}),
        json!({"name": "k000"}),
        json!({"id": "k000", "name": "x"}),
        json!({"id": {"$blob_hex": "zz"}}),
    ] {
        assert!(
            matches!(
                last_survivor(&tx, "items", &survivor.to_string()).unwrap(),
                Survivor::Unusable
            ),
            "{survivor}"
        );
    }
}
