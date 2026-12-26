use rusqlite::Connection;

use super::{synced_table_columns, ColumnReader};

const CRDT_COLUMNS: &str =
    "haex_hlc_no_sync TEXT, haex_column_hlcs_no_sync TEXT, haex_column_sigs_no_sync TEXT";

/// After each statement a reader kept across all of them must answer like one
/// that never saw the store.
#[test]
fn a_kept_reader_sees_every_schema_change() {
    let conn = Connection::open_in_memory().expect("open");
    let mut reader = ColumnReader::default();
    let steps = [
        format!("CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT, {CRDT_COLUMNS})"),
        format!("CREATE TABLE pages (id TEXT PRIMARY KEY NOT NULL, title TEXT, {CRDT_COLUMNS})"),
        "CREATE TABLE \"not a synced name\" (id TEXT)".to_string(),
        "ALTER TABLE notes ADD COLUMN extra TEXT".to_string(),
        "ALTER TABLE notes RENAME COLUMN body TO content".to_string(),
        "ALTER TABLE notes DROP COLUMN extra".to_string(),
        "ALTER TABLE notes RENAME TO swap".to_string(),
        "ALTER TABLE pages RENAME TO notes".to_string(),
        "ALTER TABLE swap RENAME TO pages".to_string(),
        "BEGIN; ALTER TABLE notes ADD COLUMN undone TEXT".to_string(),
        "ROLLBACK".to_string(),
        "DROP TABLE pages".to_string(),
        format!("CREATE TABLE pages (id TEXT PRIMARY KEY NOT NULL, other TEXT, {CRDT_COLUMNS})"),
        "DROP TABLE notes; CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL)".to_string(),
    ];
    for step in &steps {
        conn.execute_batch(step).expect("step");
        assert_eq!(
            reader.read(&conn).expect("kept reader"),
            synced_table_columns(&conn).expect("new reader"),
            "after {step}"
        );
    }

    let left = reader.read(&conn).expect("read");
    let columns = ["id", "other"].map(String::from).to_vec();
    assert_eq!(
        left.into_iter().collect::<Vec<_>>(),
        [("pages".to_string(), columns)]
    );
}
