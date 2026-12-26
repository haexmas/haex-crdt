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

/// A temporary table hides the synced one of its name from an unqualified
/// query; the synced table's definition does not change when it goes.
#[test]
fn a_temporary_table_of_the_same_name_does_not_answer_for_the_synced_one() {
    let conn = Connection::open_in_memory().expect("open");
    let mut reader = ColumnReader::default();
    let expected = |columns: &[&str]| {
        let columns = columns.iter().map(|name| name.to_string()).collect();
        [("notes".to_string(), columns)].into()
    };
    conn.execute_batch(&format!(
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT, {CRDT_COLUMNS});
         CREATE TEMP TABLE notes (id TEXT);"
    ))
    .expect("both tables");
    assert_eq!(
        reader.read(&conn).expect("hidden"),
        expected(&["id", "body"])
    );

    conn.execute_batch("ALTER TABLE main.notes ADD COLUMN extra TEXT")
        .expect("add");
    assert_eq!(
        reader.read(&conn).expect("hidden, changed"),
        expected(&["id", "body", "extra"])
    );

    conn.execute_batch("DROP TABLE temp.notes").expect("drop");
    assert_eq!(
        reader.read(&conn).expect("no longer hidden"),
        expected(&["id", "body", "extra"])
    );
}

#[test]
fn a_synced_table_with_an_unsafe_name_is_refused() {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(&format!(
        "CREATE TABLE \"a b\" (id TEXT PRIMARY KEY NOT NULL, {CRDT_COLUMNS})"
    ))
    .expect("create");

    let error = synced_table_columns(&conn).expect_err("unsafe name");

    assert!(error.to_string().contains("a b"), "{error}");
}
