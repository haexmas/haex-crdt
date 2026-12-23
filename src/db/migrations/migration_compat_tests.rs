use std::collections::BTreeMap;

use rusqlite::Connection;

use super::{index_exists, run_migrations, sha256_hex, source_from, table_exists};
use crate::migration::{MigrationName, MigrationSource, StaticMigrationSource};

#[test]
fn an_accepted_historical_digest_skips_replaced_content_and_runs_new_migrations() {
    let mut conn = Connection::open_in_memory().unwrap();
    let old_sql = "CREATE TABLE items_no_sync (id TEXT PRIMARY KEY);";
    let original = source_from(&[("0001_items", old_sql)]);
    run_migrations(&mut conn, &original).unwrap();

    let current = source_from(&[
        (
            "0001_items",
            "CREATE TABLE items_no_sync(id TEXT PRIMARY KEY);",
        ),
        ("0002_index", "CREATE INDEX items_id ON items_no_sync (id);"),
    ]);
    let compatible = HistoricalDigests {
        current,
        digests: BTreeMap::from([(
            MigrationName::from("0001_items"),
            vec![sha256_hex(old_sql.as_bytes())],
        )]),
    };

    let report = run_migrations(&mut conn, &compatible).unwrap();
    assert_eq!(report.consumer_applied, 1, "only the new migration ran");
    assert!(table_exists(&conn, "items_no_sync"));
    assert!(index_exists(&conn, "items_id"));
    assert_eq!(
        run_migrations(&mut conn, &compatible)
            .unwrap()
            .consumer_applied,
        0
    );
}

struct HistoricalDigests {
    current: StaticMigrationSource,
    digests: BTreeMap<MigrationName, Vec<String>>,
}

impl MigrationSource for HistoricalDigests {
    fn load_migration(&self, name: &MigrationName) -> crate::Result<String> {
        self.current.load_migration(name)
    }

    fn list_migrations(&self) -> crate::Result<Vec<MigrationName>> {
        self.current.list_migrations()
    }

    fn accepted_historical_digests(&self, name: &MigrationName) -> Vec<String> {
        self.digests.get(name).cloned().unwrap_or_default()
    }
}
