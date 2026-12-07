//! Opening a store written by an earlier release: legacy CRDT identifiers
//! are migrated before the current bootstrap, and a store carrying both the
//! legacy and the current shape aborts instead of merging them.

use super::*;

#[test]
fn legacy_crdt_identifiers_are_migrated_before_current_bootstrap() {
    // SHA-256 of the exact SQL shipped in v0.1.0, which its migration
    // engine journaled under the same bootstrap name used today.
    let released_digest = "9dd00af288cfadffd5e982fa4ea2f72827816e781406b984fd6092a76ed7bcdf";
    for stored_digest in [None, Some(released_digest), Some("invalid-digest")] {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE haex_crdt_configs (
             key TEXT PRIMARY KEY NOT NULL, type TEXT NOT NULL, value TEXT NOT NULL
         );
         CREATE TABLE haex_crdt_dirty_tables (
             table_name TEXT PRIMARY KEY NOT NULL, last_modified TEXT
         );
         CREATE TABLE haex_crdt_migrations (
             migration_name TEXT PRIMARY KEY NOT NULL,
             sha256_digest TEXT NOT NULL,
             applied_at TEXT NOT NULL DEFAULT (datetime('now'))
         );
         CREATE TABLE haex_app_migrations (
             migration_name TEXT PRIMARY KEY NOT NULL,
             sha256_digest TEXT NOT NULL,
             applied_at TEXT NOT NULL DEFAULT (datetime('now'))
         );
         CREATE TABLE haex_deleted_rows (
             id TEXT PRIMARY KEY NOT NULL,
             table_name TEXT NOT NULL,
             row_pks TEXT NOT NULL,
             haex_hlc TEXT,
             haex_column_hlcs TEXT NOT NULL DEFAULT '{}',
             haex_column_sigs TEXT NOT NULL DEFAULT '{}'
         );
         CREATE TABLE legacy_items (
             id TEXT PRIMARY KEY NOT NULL,
             body TEXT,
             haex_hlc TEXT,
             haex_column_hlcs TEXT NOT NULL DEFAULT '{}',
             haex_column_sigs TEXT NOT NULL DEFAULT '{}'
         );
         INSERT INTO haex_crdt_configs (key, type, value)
             VALUES ('hlc_timestamp', 'hlc', '0000000000000001/1');
         INSERT INTO haex_crdt_dirty_tables (table_name, last_modified)
             VALUES ('legacy_items', '2026-09-07 12:00:00');
         INSERT INTO legacy_items
             (id, body, haex_hlc, haex_column_hlcs, haex_column_sigs)
             VALUES ('row-1', 'preserve me', 'hlc-1', '{\"body\":\"hlc-1\"}', '{}');",
        )
        .unwrap();

        if let Some(digest) = stored_digest {
            conn.execute(
                "INSERT INTO haex_crdt_migrations
             (migration_name, sha256_digest, applied_at) VALUES (?1, ?2, '2026-09-01 12:00:00')",
                [CRATE_MIGRATIONS[0].0, digest],
            )
            .unwrap();
        }
        if stored_digest == Some("invalid-digest") {
            assert!(matches!(
                run_migrations(&mut conn, &empty_source()),
                Err(Error::MigrationContentDrift { .. })
            ));
            continue;
        }
        run_migrations(&mut conn, &empty_source()).unwrap();
        if stored_digest.is_some() {
            let applied_at: String = conn
                .query_row(
                    &format!(
                        "SELECT applied_at FROM {TABLE_CRDT_MIGRATIONS} WHERE migration_name = ?1"
                    ),
                    [CRATE_MIGRATIONS[0].0],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(applied_at, "2026-09-01 12:00:00");
        }

        for legacy in [
            "haex_crdt_configs",
            "haex_crdt_dirty_tables",
            "haex_crdt_migrations",
            "haex_app_migrations",
        ] {
            assert!(
                !table_exists(&conn, legacy),
                "legacy table still exists: {legacy}"
            );
        }
        assert!(table_exists(&conn, TABLE_CRDT_CONFIGS));
        assert!(table_exists(&conn, TABLE_CRDT_DIRTY_TABLES));
        assert!(table_exists(&conn, TABLE_CRDT_MIGRATIONS));
        assert!(table_exists(&conn, TABLE_APP_MIGRATIONS));

        let config: String = conn
            .query_row(
                &format!("SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = 'hlc_timestamp'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(config, "0000000000000001/1");

        let columns = conn
            .prepare("PRAGMA table_info(legacy_items)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(columns.iter().any(|name| name == HLC_TIMESTAMP_COLUMN));
        assert!(columns.iter().any(|name| name == COLUMN_HLCS_COLUMN));
        assert!(columns.iter().any(|name| name == COLUMN_SIGS_COLUMN));

        let row: (String, String, String) = conn
            .query_row(
                &format!(
                    "SELECT body, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN} \
                 FROM legacy_items WHERE id = 'row-1'"
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "preserve me".into(),
                "hlc-1".into(),
                "{\"body\":\"hlc-1\"}".into()
            )
        );

        let deleted_columns = conn
            .prepare("PRAGMA table_info(haex_deleted_rows)")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(deleted_columns
            .iter()
            .any(|name| name == HLC_TIMESTAMP_COLUMN));
        assert!(deleted_columns
            .iter()
            .any(|name| name == COLUMN_HLCS_COLUMN));
        assert!(deleted_columns
            .iter()
            .any(|name| name == COLUMN_SIGS_COLUMN));

        // The converted store must not be converted or bootstrapped again.
        assert_eq!(
            run_migrations(&mut conn, &empty_source())
                .unwrap()
                .crate_applied,
            0
        );
    }
}

#[test]
fn conflicting_legacy_and_current_tables_abort_without_merging() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE {TABLE_CRDT_CONFIGS} (
                 key TEXT PRIMARY KEY NOT NULL, type TEXT NOT NULL, value TEXT NOT NULL
             );
             CREATE TABLE haex_crdt_configs (
                 key TEXT PRIMARY KEY NOT NULL, type TEXT NOT NULL, value TEXT NOT NULL
             );
             INSERT INTO {TABLE_CRDT_CONFIGS} VALUES ('device_id', 'system', 'current');
             INSERT INTO haex_crdt_configs VALUES ('device_id', 'system', 'legacy');"
    ))
    .unwrap();

    let err = run_migrations(&mut conn, &empty_source()).unwrap_err();
    assert!(matches!(err, Error::MigrationCompatibility { .. }));
    assert!(table_exists(&conn, TABLE_CRDT_CONFIGS));
    assert!(table_exists(&conn, "haex_crdt_configs"));
}

#[test]
fn a_legacy_table_the_conflict_check_cannot_read_aborts_without_merging() {
    let mut conn = Connection::open_in_memory().unwrap();
    run_migrations(&mut conn, &empty_source()).unwrap();
    // A legacy table whose columns differ: the conflict check cannot read
    // `value`, and a merge would copy `payload` into `value` by position.
    conn.execute_batch(
        "CREATE TABLE haex_crdt_configs (
             key TEXT PRIMARY KEY NOT NULL, type TEXT NOT NULL, payload TEXT NOT NULL
         );
         INSERT INTO haex_crdt_configs VALUES ('legacy_only', 'system', 'p');",
    )
    .unwrap();

    let err = run_migrations(&mut conn, &empty_source()).unwrap_err();
    assert!(matches!(err, Error::Sqlite(_)), "got {err:?}");
    assert!(table_exists(&conn, "haex_crdt_configs"));
    let merged: bool = conn
        .query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {TABLE_CRDT_CONFIGS} WHERE key = 'legacy_only')"
            ),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!merged, "the unreadable legacy row must not be merged");
}

#[test]
fn a_table_carrying_both_a_legacy_and_a_current_column_aborts_without_renaming() {
    // The column analogue of the case above. SQLite cannot hold two columns
    // of one name, so the rename would fail with a raw "duplicate column
    // name"; report it as a compatibility problem instead and leave both
    // columns in place for inspection.
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE items (
             id TEXT PRIMARY KEY NOT NULL,
             body TEXT,
             haex_hlc TEXT,
             {HLC_TIMESTAMP_COLUMN} TEXT
         );"
    ))
    .unwrap();

    let err = run_migrations(&mut conn, &empty_source()).unwrap_err();
    assert!(
        matches!(err, Error::MigrationCompatibility { .. }),
        "expected MigrationCompatibility, got {err:?}"
    );
    let columns = crate::crdt::trigger::get_table_schema(&conn, "items").unwrap();
    assert!(columns.iter().any(|column| column.name == "haex_hlc"));
    assert!(columns
        .iter()
        .any(|column| column.name == HLC_TIMESTAMP_COLUMN));
}
