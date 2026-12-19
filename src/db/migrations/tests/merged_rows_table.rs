//! Migration `0008_merged_rows` creates the merge record table (spec 011,
//! R4): a synced crate table keyed by the row that merged away, so the CRDT
//! triggers cover it like any synced table.

use super::*;
use crate::crdt::columns::MERGED_ROWS_TABLE;
use crate::db::init::ensure_triggers_for_all_tables;

/// `(name, type, not null, default, position in the key)` of every column.
type Column = (String, String, bool, Option<String>, i64);

fn columns(conn: &Connection) -> Vec<Column> {
    let mut stmt = conn
        .prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)")
        .unwrap();
    stmt.query_map([MERGED_ROWS_TABLE], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn column(name: &str, not_null: bool, default: Option<&str>, key: i64) -> Column {
    (
        name.to_string(),
        "TEXT".to_string(),
        not_null,
        default.map(str::to_string),
        key,
    )
}

#[test]
fn a_fresh_store_has_the_merged_rows_table_with_crdt_triggers() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    ensure_triggers_for_all_tables(&mut conn).unwrap();

    assert_eq!(
        columns(&conn),
        [
            column("table_name", true, None, 1),
            column("merged_pks", true, None, 2),
            column("survivor_pks", true, None, 0),
            column(HLC_TIMESTAMP_COLUMN, false, None, 0),
            column(COLUMN_HLCS_COLUMN, true, Some("'{}'"), 0),
            column(COLUMN_SIGS_COLUMN, true, Some("'{}'"), 0),
        ]
    );
    let triggers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND tbl_name=?1",
            [MERGED_ROWS_TABLE],
            |r| r.get(0),
        )
        .unwrap();
    assert!(triggers > 0, "the merged rows table is synced");
}
