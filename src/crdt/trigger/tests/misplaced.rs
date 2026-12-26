//! Triggers a rename took to another table's name.

use std::collections::HashSet;

use super::*;

/// A store whose synced tables `names` each have their triggers.
fn setup_tables(names: &[&str]) -> Connection {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    register_test_udfs(&conn);
    setup_crdt_bookkeeping(&conn);
    for name in names {
        conn.execute_batch(&format!(
            "CREATE TABLE {name} (
                 id TEXT PRIMARY KEY NOT NULL,
                 value TEXT,
                 {HLC_TIMESTAMP_COLUMN} TEXT,
                 {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
                 {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
             );"
        ))
        .expect("create table");
        let tx = conn.unchecked_transaction().expect("begin");
        setup_triggers_for_table(&tx, name, false).expect("triggers");
        tx.commit().expect("commit");
    }
    conn
}

/// The tables with misplaced triggers, which must be the same read at once
/// and asked one by one.
fn misplaced(conn: &Connection, names: &[&str]) -> HashSet<String> {
    let at_once = tables_with_misplaced_triggers(conn).expect("read at once");
    let one_by_one: HashSet<String> = names
        .iter()
        .filter(|name| has_misplaced_triggers(conn, name).expect("ask one"))
        .map(|name| name.to_string())
        .collect();
    assert_eq!(at_once, one_by_one);
    at_once
}

#[test]
fn only_renamed_tables_have_misplaced_triggers() {
    let conn = setup_tables(&["kept", "old_name", "left", "right"]);
    // A trigger of the consumer says nothing about a rename.
    conn.execute_batch("CREATE TRIGGER own_trigger AFTER INSERT ON kept BEGIN SELECT 1; END;")
        .expect("consumer trigger");
    assert!(misplaced(&conn, &["kept", "old_name", "left", "right"]).is_empty());

    conn.execute_batch(
        "ALTER TABLE old_name RENAME TO new_name;
         ALTER TABLE left RENAME TO swap;
         ALTER TABLE right RENAME TO left;
         ALTER TABLE swap RENAME TO right;",
    )
    .expect("renames");

    let expected = ["new_name", "left", "right"].map(String::from);
    assert_eq!(
        misplaced(&conn, &["kept", "new_name", "left", "right"]),
        HashSet::from(expected)
    );
}
