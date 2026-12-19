//! Migration `0007_conflicts` creates the conflict table (spec 011, R5): a
//! synced crate table keyed by the displaced claim, so the CRDT triggers
//! cover it like any synced table.

use super::*;
use crate::crdt::columns::CONFLICTS_TABLE;
use crate::db::init::ensure_triggers_for_all_tables;

/// `(name, type, not null, default, position in the key)` of every column.
type Column = (String, String, bool, Option<String>, i64);

fn columns(conn: &Connection) -> Vec<Column> {
    let mut stmt = conn
        .prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)")
        .unwrap();
    stmt.query_map([CONFLICTS_TABLE], |r| {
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
fn a_fresh_store_has_the_conflict_table_with_crdt_triggers() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    ensure_triggers_for_all_tables(&mut conn).unwrap();

    assert_eq!(
        columns(&conn),
        [
            column("table_name", true, None, 1),
            column("index_name", true, None, 2),
            column("loser_pks", true, None, 3),
            column("claim_hlc", true, None, 4),
            column("claim_digest", true, None, 5),
            column("winner_pks", true, None, 0),
            column("displaced", true, None, 0),
            column("resolved", false, None, 0),
            column(HLC_TIMESTAMP_COLUMN, false, None, 0),
            column(COLUMN_HLCS_COLUMN, true, Some("'{}'"), 0),
            column(COLUMN_SIGS_COLUMN, true, Some("'{}'"), 0),
        ]
    );
    let triggers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND tbl_name=?1",
            [CONFLICTS_TABLE],
            |r| r.get(0),
        )
        .unwrap();
    assert!(triggers > 0, "the conflict table is synced");
}
