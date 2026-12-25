//! Migration `0009_origin_progress_pending` gives the origin progress the
//! columns for a request a pull has not completed (spec 013).

use super::*;
use crate::table_names::TABLE_ORIGIN_PROGRESS;

#[test]
fn a_store_from_before_keeps_its_progress_and_gains_the_columns() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    conn.execute_batch(&format!(
        "ALTER TABLE {TABLE_ORIGIN_PROGRESS} DROP COLUMN pending; \
         ALTER TABLE {TABLE_ORIGIN_PROGRESS} DROP COLUMN refused_to; \
         DELETE FROM {TABLE_CRDT_MIGRATIONS} \
         WHERE migration_name = '0009_origin_progress_pending'; \
         INSERT INTO {TABLE_ORIGIN_PROGRESS} (origin, hlc, floor) VALUES ('o', '2/a', '1/a');"
    ))
    .unwrap();

    let report = run_migrations(&mut conn, &empty_source()).unwrap();

    assert_eq!(report.crate_applied, 1);
    let row: (String, String, Option<String>, Option<String>) = conn
        .query_row(
            &format!("SELECT hlc, floor, pending, refused_to FROM {TABLE_ORIGIN_PROGRESS}"),
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(row, ("2/a".to_string(), "1/a".to_string(), None, None));
}
