//! The first open with signed changes signs every value a store holds once,
//! under its existing HLC, queues it for resend, and signs the held groups
//! (spec 003, US3-1, US3-2, US3-4, US3-5, FR-012, FR-013, FR-015; T039).

use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

use super::super::*;
use super::resend_support::{all_changes, verifies};
use super::{signed, source, Fixture};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::store;
use crate::crdt::scanner::ColumnChange;
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_HELD_GROUPS, TABLE_RESEND};

pub(super) const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT, body TEXT);",
);
/// The synced tables of [`written_by_three_origins`], the delete log
/// included.
pub(super) const TABLES: [&str; 3] = ["items", "notes", "haex_deleted_rows"];

pub(super) const NOTES: (&str, &str) = (
    "0002_notes",
    "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, text TEXT);",
);

/// The file of a store opened with `fx`, without the crate: what a store
/// written before signed changes looks like once [`downgrade`] has run on it.
pub(super) fn raw(fx: &Fixture) -> Connection {
    let conn = Connection::open(&fx.config.path).unwrap();
    conn.pragma_update(None, "key", "test-key").unwrap();
    conn
}

/// Turns the closed store of `fx` into one from before signed changes: no
/// signatures on rows or held changes, no resend entries, no upgrade record.
pub(super) fn downgrade(fx: &Fixture, tables: &[&str]) {
    let conn = raw(fx);
    for table in tables {
        conn.execute(
            &format!("UPDATE {table} SET haex_column_sigs_no_sync = '{{}}'"),
            [],
        )
        .unwrap();
    }
    conn.execute(&format!("DELETE FROM {TABLE_RESEND}"), [])
        .unwrap();
    conn.execute(
        &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key GLOB 'signatures_upgrade*'"),
        [],
    )
    .unwrap();
    for group in store::all(&conn).unwrap() {
        let unsigned: Vec<ColumnChange> = group
            .changes
            .into_iter()
            .map(|c| ColumnChange { sig: None, ..c })
            .collect();
        store::rewrite_changes(&conn, group.id, &unsigned).unwrap();
    }
}

fn peer_change(peer: &HlcService, id: &str, column: &str, value: &str) -> ColumnChange {
    signed(ColumnChange {
        table_name: "items".into(),
        row_pks: format!(r#"{{"id":"{id}"}}"#),
        column_name: column.into(),
        hlc_timestamp: peer.new_timestamp().unwrap().to_string(),
        value: json!(value),
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    })
}

/// A store with values of three origins, one held group, closed.
pub(super) fn written_by_three_origins(fx: &Fixture) {
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, title, body) VALUES ('own', 'mine', 'text')",
            &[],
        )
    })
    .unwrap();
    db.write(|tx| tx.execute("INSERT INTO notes (id, text) VALUES ('n', 'note')", &[]))
        .unwrap();
    db.write(|tx| tx.execute("INSERT INTO notes (id, text) VALUES ('gone', 'x')", &[]))
        .unwrap();
    db.write(|tx| tx.execute("DELETE FROM notes WHERE id = 'gone'", &[]))
        .unwrap();
    for n in 0..2 {
        let peer = HlcService::new_with_uuid(Uuid::new_v4());
        let id = format!("from-{n}");
        db.apply_remote_changes(vec![
            peer_change(&peer, &id, "title", "theirs"),
            peer_change(&peer, &id, "body", "their text"),
        ])
        .unwrap();
    }
    let peer = HlcService::new_with_uuid(Uuid::new_v4());
    let missing = ColumnChange {
        table_name: "later".into(),
        ..peer_change(&peer, "x", "title", "waits")
    };
    let outcome = db.apply_remote_changes(vec![signed(missing)]).unwrap();
    assert_eq!(outcome.groups.held.len(), 1);
}

/// Rows with their HLC metadata, as stored.
pub(super) fn rows(conn: &Connection, table: &str) -> Vec<Vec<Option<String>>> {
    let mut stmt = conn
        .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
        .unwrap();
    let width = stmt.column_count();
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    stmt.query_map([], |r| {
        (0..width)
            .filter(|i| names[*i] != "haex_column_sigs_no_sync")
            .map(|i| r.get::<_, Option<String>>(i))
            .collect()
    })
    .unwrap()
    .collect::<std::result::Result<_, _>>()
    .unwrap()
}

/// Resend entries as `(table, row, column, delivered_at)`.
pub(super) fn queued(conn: &Connection) -> Vec<(String, String, String, String)> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT table_name, row_pks, column_name, delivered_at FROM {TABLE_RESEND} \
             ORDER BY 1, 2, 3"
        ))
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
}

fn signatures(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT haex_column_sigs_no_sync FROM {table} ORDER BY 1"
        ))
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap()
}

#[test]
fn the_first_open_signs_and_queues_every_value_once() {
    let fx = Fixture::with_source(source(&[ITEMS, NOTES]));
    written_by_three_origins(&fx);
    downgrade(&fx, &TABLES);
    let before = (rows(&raw(&fx), "items"), rows(&raw(&fx), "notes"));

    let db = Database::open(fx.config.clone()).unwrap();

    // US3-1, US3-2: every value verifies, under the same HLC and value.
    let changes = all_changes(&db);
    let values: Vec<&ColumnChange> = changes
        .iter()
        .filter(|c| c.delivered_at.is_none())
        .collect();
    assert_eq!(values.len(), 6);
    assert!(changes.iter().all(verifies));
    drop(db);
    let conn = raw(&fx);
    assert_eq!((rows(&conn, "items"), rows(&conn, "notes")), before);

    // FR-015: every value is queued exactly once, each row as one delivery.
    let entries = queued(&conn);
    let items: Vec<_> = entries.iter().filter(|e| e.0 == "items").collect();
    assert_eq!(items.len(), 6);
    assert_eq!(entries.iter().filter(|e| e.0 == "notes").count(), 1);
    // The delete of `gone` ships again too.
    assert!(entries.iter().any(|e| e.0 == "haex_deleted_rows"));
    let mut deliveries: std::collections::BTreeMap<&str, std::collections::BTreeSet<&str>> =
        std::collections::BTreeMap::new();
    for entry in &items {
        deliveries.entry(&entry.1).or_default().insert(&entry.3);
    }
    assert_eq!(deliveries.len(), 3);
    assert!(deliveries.values().all(|d| d.len() == 1));
    let distinct: std::collections::BTreeSet<_> = deliveries.values().flatten().collect();
    assert_eq!(distinct.len(), 3, "every row is its own delivery");

    // US3-4: the held group verifies and stays held.
    let held = store::all(&conn).unwrap();
    assert_eq!(held.len(), 1);
    assert!(held[0].changes.iter().all(verifies));
    let count: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM {TABLE_HELD_GROUPS}"),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn a_second_open_signs_and_queues_nothing() {
    let fx = Fixture::with_source(source(&[ITEMS, NOTES]));
    written_by_three_origins(&fx);
    downgrade(&fx, &TABLES);
    drop(Database::open(fx.config.clone()).unwrap());
    let conn = raw(&fx);
    let after_first = (queued(&conn), signatures(&conn, "items"));
    drop(conn);

    drop(Database::open(fx.config.clone()).unwrap());

    let conn = raw(&fx);
    assert_eq!((queued(&conn), signatures(&conn, "items")), after_first);
}

#[test]
fn a_new_store_queues_nothing() {
    let fx = Fixture::with_source(source(&[ITEMS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('a', 'x')", &[]))
        .unwrap();
    drop(db);
    drop(Database::open(fx.config.clone()).unwrap());

    assert!(queued(&raw(&fx)).is_empty());
}

#[test]
fn a_new_store_resends_nothing_its_migrations_seeded() {
    let seed = (
        "0002_seed",
        "INSERT INTO items (id, title) VALUES ('s', 'seed');",
    );
    let fx = Fixture::with_source(source(&[ITEMS, seed]));

    let db = Database::open(fx.config.clone()).unwrap();

    let changes = all_changes(&db);
    assert!(!changes.is_empty(), "the seed ships as a write");
    assert!(changes.iter().all(|c| c.delivered_at.is_none()));
    assert!(changes.iter().all(verifies));
    drop(db);
    assert!(queued(&raw(&fx)).is_empty());
}

/// SC-004 at scale: 10,000 rows of 10 columns, signed and queued once.
#[test]
#[ignore = "SC-004 at 100,000 values; run in release"]
fn the_upgrade_signs_and_queues_100_000_values() {
    let columns: Vec<String> = (0..10).map(|i| format!("c{i}")).collect();
    let create = format!(
        "CREATE TABLE wide (id INTEGER PRIMARY KEY NOT NULL, {});",
        columns
            .iter()
            .map(|c| format!("{c} TEXT"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let fx = Fixture::with_source(source(&[("0001_wide", create.as_str())]));
    let db = Database::open(fx.config.clone()).unwrap();
    let insert = format!(
        "INSERT INTO wide (id, {}) VALUES (?1, {})",
        columns.join(", "),
        columns.iter().map(|_| "'v'").collect::<Vec<_>>().join(", ")
    );
    db.write(|tx| {
        for id in 0..10_000i64 {
            tx.execute(&insert, &[&id])?;
        }
        Ok(())
    })
    .unwrap();
    drop(db);
    downgrade(&fx, &["wide"]);

    let started = std::time::Instant::now();
    let db = Database::open(fx.config.clone()).unwrap();
    println!("upgrade of 100,000 values: {:?}", started.elapsed());

    let changes = db
        .scan_table_for_local_changes("wide", None, crate::ScanFilters::default())
        .unwrap();
    assert_eq!(changes.len(), 200_000, "each value once, and once resent");
    assert!(changes.iter().all(verifies));
    drop(db);
    assert_eq!(queued(&raw(&fx)).len(), 100_000);
}
