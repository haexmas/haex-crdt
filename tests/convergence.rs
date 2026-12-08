//! Convergence of replicas that change the same rows concurrently.
//!
//! Each test opens independent stores, lets them write without seeing each
//! other, then exchanges what each wrote locally through the public scan and
//! apply API. Whatever order the batches arrive in, every replica must end
//! with the same rows, and a cell both replicas wrote must hold the value of
//! the write with the newer HLC.

use std::collections::BTreeMap;
use std::sync::Arc;

use haex_crdt::{
    compare_hlc_strings, ColumnChange, Database, DatabaseConfig, MigrationName, ScanFilters,
    SqlCipherKey, StaticDeviceId, StaticMigrationSource, TestSigner, DEFAULT_TRIGGER_VERSION,
};
use tempfile::TempDir;
use uuid::Uuid;

type Row = (String, Option<String>, Option<String>);

struct Replica {
    _dir: TempDir,
    db: Database,
    device: Uuid,
}

fn replica() -> Replica {
    let dir = TempDir::new().expect("tempdir");
    let device = Uuid::new_v4();
    let mut migrations = BTreeMap::new();
    migrations.insert(
        MigrationName::from("0001_notes"),
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);".to_string(),
    );
    let db = Database::open(DatabaseConfig {
        path: dir.path().join("replica.db"),
        key: SqlCipherKey::new("convergence-test-key"),
        create_if_missing: true,
        bootstrap: Arc::new(StaticDeviceId(device)),
        signature_provider: Arc::new(TestSigner::new("vault")),
        migration_source: Arc::new(StaticMigrationSource(migrations)),
        trigger_version: DEFAULT_TRIGGER_VERSION,
        max_transaction_bytes: haex_crdt::MAX_CRDT_TRANSACTION_BYTES,
        max_value_bytes: haex_crdt::MAX_VALUE_BYTES,
        hold_limits: haex_crdt::HoldLimits::default(),
        hold_policy: Arc::new(haex_crdt::NoHoldPolicy),
    })
    .expect("open replica");
    Replica {
        _dir: dir,
        db,
        device,
    }
}

impl Replica {
    fn write(&self, sql: &str) {
        self.db
            .write(|tx| tx.execute(sql, &[]))
            .unwrap_or_else(|err| panic!("write `{sql}` failed: {err}"));
    }

    /// Every change this replica wrote itself, across all dirty tables; the
    /// origin filter keeps changes it received from being sent back.
    fn local_changes(&self) -> Vec<ColumnChange> {
        let tables = self.db.scan_dirty_tables().expect("scan dirty tables");
        tables
            .iter()
            .flat_map(|table| {
                let filters = ScanFilters {
                    origin_node: Some(self.device),
                    ..ScanFilters::default()
                };
                self.db
                    .scan_table_for_local_changes(table, None, filters)
                    .unwrap_or_else(|err| panic!("scan `{table}` failed: {err}"))
            })
            .collect()
    }

    fn apply(&self, changes: &[ColumnChange]) -> haex_crdt::ApplyReport {
        self.db
            .apply_remote_changes(changes.to_vec())
            .expect("apply remote changes")
            .report
    }

    fn rows(&self) -> Vec<Row> {
        self.db
            .read(|ro| {
                ro.query_map("SELECT id, title, body FROM notes ORDER BY id", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(haex_crdt::Error::from)
            })
            .expect("read notes")
    }
}

/// Two replicas that already share `rows`, seeded on the first one.
fn shared_pair(seed: &str) -> (Replica, Replica) {
    let a = replica();
    let b = replica();
    a.write(seed);
    b.apply(&a.local_changes());
    assert_eq!(a.rows(), b.rows(), "seeding must leave both replicas equal");
    (a, b)
}

/// Exchanges both replicas' own changes twice: a replica that keeps a row
/// against the other's delete stamps it anew, and that write ships in the
/// second round.
fn exchange(a: &Replica, b: &Replica) {
    for _ in 0..2 {
        let from_a = a.local_changes();
        let from_b = b.local_changes();
        a.apply(&from_b);
        b.apply(&from_a);
    }
}

/// The HLC of the last change `changes` carries for `column`.
fn column_hlc(changes: &[ColumnChange], column: &str) -> String {
    changes
        .iter()
        .filter(|change| change.table_name == "notes" && change.column_name == column)
        .map(|change| change.hlc_timestamp.clone())
        .max_by(|x, y| compare_hlc_strings(x, y))
        .unwrap_or_else(|| panic!("no change for column `{column}`"))
}

#[test]
fn concurrent_writes_to_one_cell_converge_on_the_newer_write() {
    let (a, b) = shared_pair("INSERT INTO notes (id, title) VALUES ('n1', 'draft')");
    a.write("UPDATE notes SET title = 'from a' WHERE id = 'n1'");
    b.write("UPDATE notes SET title = 'from b' WHERE id = 'n1'");
    let newer = if compare_hlc_strings(
        &column_hlc(&a.local_changes(), "title"),
        &column_hlc(&b.local_changes(), "title"),
    )
    .is_gt()
    {
        "from a"
    } else {
        "from b"
    };

    exchange(&a, &b);

    assert_eq!(a.rows(), b.rows(), "replicas must converge");
    assert_eq!(a.rows()[0].1.as_deref(), Some(newer));
}

#[test]
fn concurrent_writes_to_different_columns_of_one_row_both_survive() {
    let (a, b) = shared_pair("INSERT INTO notes (id, title, body) VALUES ('n1', 't0', 'b0')");
    a.write("UPDATE notes SET title = 'title from a' WHERE id = 'n1'");
    b.write("UPDATE notes SET body = 'body from b' WHERE id = 'n1'");

    exchange(&a, &b);

    let expected = vec![(
        "n1".to_string(),
        Some("title from a".to_string()),
        Some("body from b".to_string()),
    )];
    assert_eq!(a.rows(), expected);
    assert_eq!(b.rows(), expected);
}

#[test]
fn batches_arriving_in_opposite_orders_converge() {
    let (a, b) = shared_pair("INSERT INTO notes (id, title) VALUES ('n1', 'draft')");
    a.write("UPDATE notes SET title = 'from a' WHERE id = 'n1'");
    a.write("INSERT INTO notes (id, title) VALUES ('only-a', 'a')");
    b.write("UPDATE notes SET title = 'from b', body = 'b' WHERE id = 'n1'");
    b.write("INSERT INTO notes (id, title) VALUES ('only-b', 'b')");
    let from_a = a.local_changes();
    let from_b = b.local_changes();

    let a_then_b = replica();
    a_then_b.apply(&from_a);
    a_then_b.apply(&from_b);
    let b_then_a = replica();
    b_then_a.apply(&from_b);
    b_then_a.apply(&from_a);
    exchange(&a, &b);

    assert_eq!(a_then_b.rows(), b_then_a.rows());
    assert_eq!(a_then_b.rows(), a.rows());
    assert_eq!(a.rows(), b.rows());
    assert_eq!(a.rows().len(), 3);
}

#[test]
fn applying_the_same_batch_again_changes_nothing() {
    let a = replica();
    let b = replica();
    a.write("INSERT INTO notes (id, title, body) VALUES ('n1', 't', 'b')");
    a.write("UPDATE notes SET title = 't2' WHERE id = 'n1'");
    let changes = a.local_changes();

    let first = b.apply(&changes);
    let after_first = b.rows();
    let second = b.apply(&changes);

    assert!(first.applied > 0, "first apply must land: {first:?}");
    assert_eq!(
        second.applied, 0,
        "a replayed batch must not write: {second:?}"
    );
    assert_eq!(b.rows(), after_first);
    assert_eq!(b.rows(), a.rows());
}

#[test]
fn a_delete_and_an_older_concurrent_edit_converge_on_no_row() {
    let (a, b) = shared_pair("INSERT INTO notes (id, title, body) VALUES ('n1', 't', 'b')");
    b.write("UPDATE notes SET title = 'edited' WHERE id = 'n1'");
    a.write("DELETE FROM notes WHERE id = 'n1'");

    exchange(&a, &b);

    assert_eq!(a.rows(), Vec::<Row>::new());
    assert_eq!(b.rows(), Vec::<Row>::new());
}

#[test]
#[ignore = "a restamp leaves columns unsigned; resend replaces it in spec 003 phase 7 (T045)"]
fn a_delete_and_a_newer_concurrent_edit_converge() {
    let (a, b) = shared_pair("INSERT INTO notes (id, title, body) VALUES ('n1', 't', 'b')");
    a.write("DELETE FROM notes WHERE id = 'n1'");
    b.write("UPDATE notes SET title = 'edited' WHERE id = 'n1'");

    exchange(&a, &b);

    let kept = vec![(
        "n1".to_string(),
        Some("edited".to_string()),
        Some("b".to_string()),
    )];
    assert_eq!(b.rows(), kept);
    assert_eq!(
        a.rows(),
        kept,
        "the deleting replica must get the whole row back"
    );
}
