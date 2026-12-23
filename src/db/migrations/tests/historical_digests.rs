//! A consumer source may accept the digest of earlier content of a migration
//! (`MigrationSource::accepted_historical_digests`).

use super::*;
use crate::migration::MigrationSource;

const OLD_SQL: &str = "CREATE TABLE items_no_sync (id TEXT PRIMARY KEY);";
const NEW_SQL: &str = "CREATE TABLE items_no_sync(id TEXT PRIMARY KEY);";

#[test]
fn an_accepted_historical_digest_skips_replaced_content_and_runs_new_migrations() {
    let mut conn = store_with_old_content();
    let compatible = HistoricalDigests {
        current: source_from(&[
            ("0001_items", NEW_SQL),
            ("0002_index", "CREATE INDEX items_id ON items_no_sync (id);"),
        ]),
        accepted: ("0001_items", sha256_hex(OLD_SQL.as_bytes())),
    };

    let report = run_migrations(&mut conn, &compatible).unwrap();
    assert_eq!(report.consumer_applied, 1, "only the new migration ran");
    assert!(index_exists(&conn, "items_id"));
    assert_eq!(
        journaled_digest(&conn, "0001_items"),
        sha256_hex(OLD_SQL.as_bytes()),
        "the journal keeps the digest of what was applied"
    );
    assert_eq!(
        run_migrations(&mut conn, &compatible)
            .unwrap()
            .consumer_applied,
        0
    );
}

#[test]
fn a_stored_digest_the_source_does_not_list_for_that_migration_is_drift() {
    let old_digest = sha256_hex(OLD_SQL.as_bytes());
    for accepted in [
        ("0001_items", sha256_hex(b"some other content")),
        ("0002_index", old_digest.clone()),
    ] {
        let mut conn = store_with_old_content();
        let source = HistoricalDigests {
            current: source_from(&[
                ("0001_items", NEW_SQL),
                ("0002_index", "CREATE INDEX items_id ON items_no_sync (id);"),
            ]),
            accepted,
        };

        match run_migrations(&mut conn, &source).unwrap_err() {
            Error::MigrationContentDrift { name, expected, .. } => {
                assert_eq!(name, "0001_items");
                assert_eq!(expected, old_digest);
            }
            other => panic!("expected MigrationContentDrift, got {other:?}"),
        }
        assert!(!index_exists(&conn, "items_id"), "nothing was applied");
    }
}

fn store_with_old_content() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &source_from(&[("0001_items", OLD_SQL)])).unwrap();
    conn
}

fn journaled_digest(conn: &Connection, name: &str) -> String {
    conn.query_row(
        &format!("SELECT sha256_digest FROM {TABLE_APP_MIGRATIONS} WHERE migration_name = ?1"),
        [name],
        |r| r.get(0),
    )
    .unwrap()
}

/// `current`, accepting one historical digest for one migration.
struct HistoricalDigests {
    current: StaticMigrationSource,
    accepted: (&'static str, String),
}

impl MigrationSource for HistoricalDigests {
    fn load_migration(&self, name: &MigrationName) -> crate::Result<String> {
        self.current.load_migration(name)
    }

    fn list_migrations(&self) -> crate::Result<Vec<MigrationName>> {
        self.current.list_migrations()
    }

    fn accepted_historical_digests(&self, name: &MigrationName) -> Vec<String> {
        let (accepted_name, digest) = &self.accepted;
        if name.as_str() == *accepted_name {
            vec![digest.clone()]
        } else {
            Vec::new()
        }
    }
}
