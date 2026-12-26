use rusqlite::Connection;

use super::{synced_table_columns, ColumnReader, SyncedColumns};

const CRDT_COLUMNS: &str =
    "haex_hlc_no_sync TEXT, haex_column_hlcs_no_sync TEXT, haex_column_sigs_no_sync TEXT";

/// The synced tables with their columns.
fn tables(expected: &[(&str, &[&str])]) -> SyncedColumns {
    expected
        .iter()
        .map(|(table, columns)| {
            let columns = columns.iter().map(|name| name.to_string()).collect();
            (table.to_string(), columns)
        })
        .collect()
}

/// After each statement a reader kept across all of them must answer like one
/// that never saw the store.
#[test]
fn a_kept_reader_sees_every_schema_change() {
    let conn = Connection::open_in_memory().expect("open");
    let mut reader = ColumnReader::default();
    let mut after = |sql: &str, expected: &[(&str, &[&str])]| {
        conn.execute_batch(sql).expect("step");
        let expected = tables(expected);
        assert_eq!(reader.read(&conn).expect("kept"), expected, "after {sql}");
        assert_eq!(synced_table_columns(&conn).expect("new"), expected);
    };
    let create = |table: &str, column: &str| {
        format!(
            "CREATE TABLE {table} (id TEXT PRIMARY KEY NOT NULL, {column} TEXT, {CRDT_COLUMNS})"
        )
    };
    let body: &[&str] = &["id", "body"];
    let content: &[&str] = &["id", "content"];
    let title: &[&str] = &["id", "title"];

    after(&create("notes", "body"), &[("notes", body)]);
    after(
        &create("pages", "title"),
        &[("notes", body), ("pages", title)],
    );
    after(
        "CREATE TABLE \"not a synced name\" (id TEXT)",
        &[("notes", body), ("pages", title)],
    );
    after(
        "ALTER TABLE notes ADD COLUMN extra TEXT",
        &[("notes", &["id", "body", "extra"]), ("pages", title)],
    );
    after(
        "ALTER TABLE notes RENAME COLUMN body TO content",
        &[("notes", &["id", "content", "extra"]), ("pages", title)],
    );
    after(
        "ALTER TABLE notes DROP COLUMN extra",
        &[("notes", content), ("pages", title)],
    );
    after(
        "ALTER TABLE notes RENAME TO swap",
        &[("pages", title), ("swap", content)],
    );
    after(
        "ALTER TABLE pages RENAME TO notes; ALTER TABLE swap RENAME TO pages",
        &[("notes", title), ("pages", content)],
    );
    after(
        "BEGIN; ALTER TABLE notes ADD COLUMN undone TEXT",
        &[("notes", &["id", "title", "undone"]), ("pages", content)],
    );
    after("ROLLBACK", &[("notes", title), ("pages", content)]);
    after(
        &format!("DROP TABLE pages; {}", create("pages", "other")),
        &[("notes", title), ("pages", &["id", "other"])],
    );
    after(
        "DROP TABLE notes; CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL)",
        &[("pages", &["id", "other"])],
    );
}

/// A temporary table hides the synced one of its name from an unqualified
/// query; the synced table's definition does not change when it goes.
#[test]
fn a_temporary_table_of_the_same_name_does_not_answer_for_the_synced_one() {
    let conn = Connection::open_in_memory().expect("open");
    let mut reader = ColumnReader::default();
    conn.execute_batch(&format!(
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT, {CRDT_COLUMNS});
         CREATE TEMP TABLE notes (id TEXT);"
    ))
    .expect("both tables");
    assert_eq!(
        reader.read(&conn).expect("hidden"),
        tables(&[("notes", &["id", "body"])])
    );

    conn.execute_batch("ALTER TABLE main.notes ADD COLUMN extra TEXT")
        .expect("add");
    assert_eq!(
        reader.read(&conn).expect("hidden, changed"),
        tables(&[("notes", &["id", "body", "extra"])])
    );

    conn.execute_batch("DROP TABLE temp.notes").expect("drop");
    assert_eq!(
        reader.read(&conn).expect("no longer hidden"),
        tables(&[("notes", &["id", "body", "extra"])])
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
