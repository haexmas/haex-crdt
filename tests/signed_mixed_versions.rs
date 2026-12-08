//! A store left behind by the version before signed changes, next to an
//! upgraded one: its unsigned changes are refused, and once it is opened,
//! and so upgraded, its values reach the other store as resends through a
//! relay that serves by per-origin progress (spec 003, US3-6, FR-015,
//! FR-016).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use haex_crdt::rusqlite::Connection;
use haex_crdt::{
    hlc_is_newer, hlc_origin, ColumnChange, Database, DatabaseConfig, MigrationName, RefusalReason,
    ScanFilters, SqlCipherKey, StaticDeviceId, StaticMigrationSource, TestSigner,
    DEFAULT_TRIGGER_VERSION, TABLE_CRDT_CONFIGS, TABLE_RESEND,
};
use tempfile::TempDir;
use uuid::Uuid;

const KEY: &str = "mixed-versions-key";

fn config(dir: &TempDir, device: Uuid) -> DatabaseConfig {
    let mut migrations = BTreeMap::new();
    migrations.insert(
        MigrationName::from("0001_notes"),
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);".to_string(),
    );
    DatabaseConfig {
        path: dir.path().join("store.db"),
        key: SqlCipherKey::new(KEY),
        create_if_missing: true,
        bootstrap: Arc::new(StaticDeviceId(device)),
        signature_provider: Arc::new(TestSigner::new("vault")),
        migration_source: Arc::new(StaticMigrationSource(migrations)),
        trigger_version: DEFAULT_TRIGGER_VERSION,
        max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
        max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
        hold_limits: haex_crdt::HoldLimits::default(),
        hold_policy: Arc::new(haex_crdt::NoHoldPolicy),
    }
}

fn own_changes(db: &Database) -> Vec<ColumnChange> {
    let filters = ScanFilters {
        origin_node: Some(db.device_id()),
        ..ScanFilters::default()
    };
    db.scan_table_for_local_changes("notes", None, filters)
        .expect("scan")
}

fn rows(db: &Database) -> Vec<(String, Option<String>, Option<String>)> {
    db.read(|ro| {
        ro.query_map("SELECT id, title, body FROM notes ORDER BY id", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(haex_crdt::Error::from)
    })
    .expect("rows")
}

/// What the version before signed changes leaves in a store: no
/// signatures, no resend entries, no upgrade record.
fn downgrade(path: &Path) {
    let conn = Connection::open(path).expect("open file");
    conn.pragma_update(None, "key", KEY).expect("key");
    conn.execute_batch(&format!(
        "UPDATE notes SET haex_column_sigs_no_sync = '{{}}';
         DELETE FROM {TABLE_RESEND};
         DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key GLOB 'signatures_upgrade*';"
    ))
    .expect("downgrade");
}

/// The relay: everything a store uploaded, served to another store past
/// that store's progress for the origin of each change's delivery HLC.
fn serve(log: &[ColumnChange], to: &Database) -> Vec<ColumnChange> {
    let progress = to.progress().expect("progress");
    log.iter()
        .filter(|change| {
            let delivery = change.delivery_hlc();
            let origin = hlc_origin(delivery).expect("delivery origin");
            progress
                .get(&origin)
                .is_none_or(|reached| hlc_is_newer(delivery, reached))
        })
        .cloned()
        .collect()
}

#[test]
fn an_old_stores_values_arrive_signed_once_it_upgrades() {
    let (dir_a, dir_b) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let a = Database::open(config(&dir_a, Uuid::new_v4())).expect("open a");
    let b_config = config(&dir_b, Uuid::new_v4());
    let b = Database::open(b_config.clone()).expect("open b");
    b.write(|tx| {
        tx.execute(
            "INSERT INTO notes (id, title, body) VALUES ('n1', 'old', 'text')",
            &[],
        )
    })
    .unwrap();
    b.write(|tx| tx.execute("INSERT INTO notes (id, title) VALUES ('n2', 'other')", &[]))
        .unwrap();
    // What B sent before it upgraded: its writes, unsigned.
    let unsigned: Vec<ColumnChange> = own_changes(&b)
        .into_iter()
        .map(|c| ColumnChange { sig: None, ..c })
        .collect();
    drop(b);
    downgrade(&b_config.path);

    // FR-016: an upgraded store refuses them, and its progress passes them.
    let outcome = a.apply_remote_changes(unsigned.clone()).unwrap();
    assert!(rows(&a).is_empty());
    assert_eq!(outcome.report.refused_signature, unsigned.len());
    assert!(outcome
        .groups
        .refused
        .iter()
        .all(|r| matches!(r.reason, RefusalReason::Signature { .. })));
    let mut log = unsigned;

    // US3-6: B upgrades on open; its resends get past A's progress.
    let b = Database::open(b_config).expect("reopen b");
    log.extend(own_changes(&b));
    let served = serve(&log, &a);
    assert!(!served.is_empty());
    assert!(served.iter().any(|change| change.sig.is_some()));
    assert!(served
        .iter()
        .filter(|change| change.sig.is_some())
        .all(|change| change.delivered_at.is_some()));
    a.apply_remote_changes(served).unwrap();

    assert_eq!(rows(&a), rows(&b));
    assert_eq!(rows(&a).len(), 2);
}
