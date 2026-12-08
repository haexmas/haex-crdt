//! A delete on one store against a concurrent update of the same row on
//! another. A newer update keeps the whole row on both stores; an update
//! that changes no value ships nothing and loses to the delete everywhere.

use super::super::*;
use super::{source, Fixture};
use crate::crdt::columns::{COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::scanner::{ColumnChange, ScanFilters};

const NULLABLE: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
const NOT_NULL: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL);",
);

type Row = (String, Option<String>, Option<String>);

fn open(schema: (&str, &str)) -> Database {
    Database::open(Fixture::with_source(source(&[schema])).config).unwrap()
}

/// What a relay forwards: this store's own changes since `after`.
fn own_changes(db: &Database, after: Option<&str>) -> Vec<ColumnChange> {
    db.scan_dirty_tables()
        .unwrap()
        .iter()
        .flat_map(|table| {
            let filters = ScanFilters {
                origin_node: Some(db.device_id()),
                ..ScanFilters::default()
            };
            db.scan_table_for_local_changes(table, after, filters)
                .unwrap()
        })
        .collect()
}

fn write(db: &Database, sql: &str) {
    db.write(|tx| tx.execute(sql, &[])).unwrap();
}

fn rows(db: &Database) -> Vec<Row> {
    db.read(|ro| {
        ro.query_map("SELECT id, title, body FROM items ORDER BY id", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(Error::from)
    })
    .unwrap()
}

/// Two stores sharing the row `a`, then each one's later writes exchanged.
fn shared(schema: (&str, &str)) -> (Database, Database) {
    let (a, b) = (open(schema), open(schema));
    write(
        &a,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    b.apply_remote_changes(own_changes(&a, None)).unwrap();
    (a, b)
}

fn exchange(a: &Database, b: &Database) {
    let (from_a, from_b) = (own_changes(a, None), own_changes(b, None));
    a.apply_remote_changes(from_b).unwrap();
    b.apply_remote_changes(from_a).unwrap();
    // The store that kept the row stamped it anew; that write ships next.
    let (from_a, from_b) = (own_changes(a, None), own_changes(b, None));
    a.apply_remote_changes(from_b).unwrap();
    b.apply_remote_changes(from_a).unwrap();
}

fn full_row(title: &str) -> Vec<Row> {
    vec![("a".into(), Some(title.into()), Some("b".into()))]
}

#[test]
#[ignore = "a restamp leaves columns unsigned; resend replaces it in spec 003 phase 7 (T045)"]
fn a_newer_edit_keeps_the_whole_row_on_the_deleting_store() {
    let (a, b) = shared(NULLABLE);
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 'edited' WHERE id = 'a'");

    exchange(&a, &b);

    assert_eq!(rows(&b), full_row("edited"));
    assert_eq!(
        rows(&a),
        full_row("edited"),
        "the deleting store lost `body`"
    );
}

#[test]
#[ignore = "a restamp leaves columns unsigned; resend replaces it in spec 003 phase 7 (T045)"]
fn a_newer_edit_keeps_a_row_with_not_null_columns_on_the_deleting_store() {
    let (a, b) = shared(NOT_NULL);
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 'edited' WHERE id = 'a'");

    exchange(&a, &b);

    assert_eq!(rows(&b), full_row("edited"));
    assert_eq!(rows(&a), full_row("edited"));
}

#[test]
fn an_update_changing_no_value_loses_to_an_older_delete_on_both_stores() {
    let (a, b) = shared(NULLABLE);
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 't' WHERE id = 'a'");

    exchange(&a, &b);

    assert_eq!(rows(&a), Vec::<Row>::new());
    assert_eq!(rows(&b), Vec::<Row>::new());
}

#[test]
#[ignore = "a restamp leaves columns unsigned; resend replaces it in spec 003 phase 7 (T045)"]
fn a_replayed_delete_does_not_stamp_the_kept_row_again() {
    let (a, b) = shared(NULLABLE);
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let delete = own_changes(&a, None);
    exchange(&a, &b);
    let settled = own_changes(&b, None);
    let cursor = crate::hlc_max(settled.iter().map(|c| c.hlc_timestamp.as_str()))
        .unwrap()
        .to_string();

    b.apply_remote_changes(delete).unwrap();

    assert_eq!(own_changes(&b, Some(&cursor)), Vec::new());
    assert_eq!(rows(&b), full_row("edited"));
}

/// The deleting store holds the row with only the columns the newer edit
/// shipped. A later local write of one of them must not ship the others,
/// which it never wrote, over the whole row the other store sends back.
#[test]
#[ignore = "a restamp leaves columns unsigned; resend replaces it in spec 003 phase 7 (T045)"]
fn a_write_on_the_brought_back_row_does_not_ship_the_columns_it_lacks() {
    let (a, b) = shared(NULLABLE);
    let seeded = own_changes(&a, None);
    let cursor = crate::hlc_max(seeded.iter().map(|c| c.hlc_timestamp.as_str()))
        .unwrap()
        .to_string();
    let upsert = "INSERT INTO items (id, title) VALUES ('a', NULL) \
                  ON CONFLICT(id) DO UPDATE SET title = excluded.title";
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, upsert);
    a.apply_remote_changes(own_changes(&b, Some(&cursor)))
        .unwrap();
    b.apply_remote_changes(own_changes(&a, Some(&cursor)))
        .unwrap();
    write(&a, upsert);

    exchange(&a, &b);

    let kept = vec![("a".to_string(), None, Some("b".to_string()))];
    assert_eq!(rows(&b), kept);
    assert_eq!(rows(&a), kept, "the deleting store shipped an empty `body`");
}

fn row_text(db: &Database, column: &str) -> Option<String> {
    let sql = format!("SELECT {column} FROM items WHERE id = 'a'");
    db.read(|ro| ro.query_row(&sql, [], |r| r.get(0)).map_err(Error::from))
        .unwrap()
}

/// A row with a column this store never wrote (absent from its column-HLC
/// map) gives a replayed delete nothing to stamp, so the replay leaves the
/// row as it is.
#[test]
fn a_replayed_delete_leaves_a_row_with_an_unwritten_column_alone() {
    let (a, b) = (open(NULLABLE), open(NULLABLE));
    write(
        &a,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    let title_only: Vec<ColumnChange> = own_changes(&a, None)
        .into_iter()
        .filter(|c| c.column_name == "title")
        .collect();
    b.apply_remote_changes(title_only).unwrap();
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 'edited' WHERE id = 'a'");
    let delete = own_changes(&a, None);

    b.apply_remote_changes(delete.clone()).unwrap();
    let stamped = row_text(&b, HLC_TIMESTAMP_COLUMN);
    b.apply_remote_changes(delete).unwrap();

    assert_eq!(row_text(&b, HLC_TIMESTAMP_COLUMN), stamped);
    assert_eq!(rows(&b), vec![("a".into(), Some("edited".into()), None)]);
}

/// A signature covers the column's HLC: the columns the restamp gives a new
/// HLC lose theirs, the columns it leaves alone keep theirs.
#[test]
#[ignore = "a restamp leaves columns unsigned; resend replaces it in spec 003 phase 7 (T045)"]
fn a_restamp_removes_the_signatures_of_the_columns_it_stamps() {
    let a = open(NULLABLE);
    let mut fixture = Fixture::with_source(source(&[NULLABLE]));
    fixture.config.signature_provider = std::sync::Arc::new(super::EchoSignatureProvider);
    let b = Database::open(fixture.config).unwrap();
    write(
        &a,
        "INSERT INTO items (id, title, body) VALUES ('a', 't', 'b')",
    );
    let signed: Vec<ColumnChange> = own_changes(&a, None)
        .into_iter()
        .map(|mut change| {
            change.sig = Some(serde_json::json!(format!("{}-sig", change.column_name)));
            change
        })
        .collect();
    b.apply_remote_changes(signed).unwrap();
    write(&a, "DELETE FROM items WHERE id = 'a'");
    write(&b, "UPDATE items SET title = 'edited' WHERE id = 'a'");

    b.apply_remote_changes(own_changes(&a, None)).unwrap();

    let sigs: serde_json::Value =
        serde_json::from_str(&row_text(&b, COLUMN_SIGS_COLUMN).unwrap()).unwrap();
    assert_eq!(
        sigs.get("body"),
        None,
        "the restamped column kept its signature"
    );
    assert_eq!(sigs.get("title"), Some(&serde_json::json!("title-sig")));
}
