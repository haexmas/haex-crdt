//! Migration `0008_merged_into` gives the delete log a nullable column
//! naming the survivor a deleted row merged into (spec 011, R4).

use super::*;
use crate::crdt::columns::{DELETED_ROWS_TABLE, MERGED_INTO_COLUMN};

#[test]
fn a_fresh_store_has_a_nullable_merged_into_column_in_the_delete_log() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();

    let column: (String, bool, Option<String>) = conn
        .query_row(
            "SELECT type, \"notnull\", dflt_value FROM pragma_table_info(?1) WHERE name = ?2",
            [DELETED_ROWS_TABLE, MERGED_INTO_COLUMN],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();

    assert_eq!(column, ("TEXT".to_string(), false, None));
}
