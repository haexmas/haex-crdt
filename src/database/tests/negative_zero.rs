//! Negative zero (spec 014, US6): it is signed, shipped and compared as
//! zero, and a store with signatures over the other spelling renews them.

use rusqlite::params;
use serde_json::{json, Value as JsonValue};

use super::super::*;
use super::held_support::{store, GrowingSource, Store};
use super::hex;
use super::renamed_columns::hlcs;
use super::resend_support::verifies;
use crate::crdt::columns::{COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE};
use crate::signature::{SignatureProvider, TestSigner};
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_HELD_GROUPS};
use crate::ColumnChange;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, n);\n--> statement-breakpoint\n\
     CREATE TABLE points (x PRIMARY KEY NOT NULL, label TEXT);",
);

fn open() -> Store {
    store(GrowingSource::with(&[ITEMS]))
}

fn all(db: &Database, table: &str) -> Vec<ColumnChange> {
    db.scan_table_for_local_changes(table, None, ScanFilters::default())
        .unwrap()
}

/// The preimage an earlier version signed, which spelled the sign.
fn earlier_preimage(change: &ColumnChange, value: &str) -> Vec<u8> {
    [
        &change.table_name,
        &change.row_pks,
        &change.column_name,
        &change.hlc_timestamp,
        value,
    ]
    .iter()
    .flat_map(|part| {
        let length = u32::try_from(part.len()).unwrap().to_be_bytes();
        length.into_iter().chain(part.bytes()).collect::<Vec<_>>()
    })
    .collect()
}

fn sign(preimage: &[u8]) -> String {
    hex(&TestSigner::new("vault").sign_column(preimage).unwrap())
}

#[test]
fn a_negative_zero_ships_as_zero_and_verifies() {
    let (a, b) = (open(), open());
    a.db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, n) VALUES ('a', ?1)",
            params![-0.0_f64],
        )?;
        tx.execute(
            "INSERT INTO points (x, label) VALUES (?1, 'l')",
            params![-0.0_f64],
        )
    })
    .unwrap();
    for table in ["items", "points"] {
        let changes = all(&a.db, table);
        assert!(changes.iter().all(verifies), "{table}: {changes:?}");
        for change in &changes {
            let shipped = format!("{} {}", change.row_pks, change.value);
            assert!(!shipped.contains("-0"), "{table}: {shipped}");
        }
        let outcome = b.db.apply_remote_changes(changes).unwrap();
        assert_eq!(outcome.report.applied, 1, "{table}");
    }
    let back = b.db.apply_remote_changes(all(&a.db, "items")).unwrap();
    assert_eq!(back.report.skipped_stale, 1);
    assert_eq!(b.count("SELECT COUNT(*) FROM points WHERE x = 0"), 1);
}

#[test]
fn a_row_keyed_by_negative_zero_is_deleted_everywhere() {
    let (a, b) = (open(), open());
    a.db.write(|tx| {
        tx.execute(
            "INSERT INTO points (x, label) VALUES (?1, 'l')",
            params![-0.0_f64],
        )
    })
    .unwrap();
    b.db.apply_remote_changes(all(&a.db, "points")).unwrap();
    a.write("DELETE FROM points");
    let log = all(&a.db, DELETED_ROWS_TABLE);
    assert!(log.iter().any(|c| c.value == json!(r#"{"x":0.0}"#)));
    b.db.apply_remote_changes(log).unwrap();
    assert_eq!(b.count("SELECT COUNT(*) FROM points"), 0);
}

/// Puts `a` back to what the previous version left: no record of the pass.
fn forget_the_pass(db: &Database) {
    db.with_locked_conn(|conn| {
        let removed = conn.execute(
            &format!("DELETE FROM {TABLE_CRDT_CONFIGS} WHERE key = 'negative_zero_signatures'"),
            [],
        )?;
        assert_eq!(removed, 1);
        Ok(())
    })
    .unwrap();
}

#[test]
fn the_upgrade_renews_signatures_over_a_negative_zero_once() {
    let a = open();
    a.db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, n) VALUES ('a', ?1)",
            params![-0.0_f64],
        )?;
        tx.execute("INSERT INTO items (id, n) VALUES ('b', 1.5)", params![])
    })
    .unwrap();
    let change = all(&a.db, "items").remove(0);
    let before = hlcs(&a.db, "items", "a");
    let earlier = json!({ "n": sign(&earlier_preimage(&change, "-0.0")) }).to_string();
    a.db.with_locked_conn(|conn| {
        conn.execute(
            &format!("UPDATE items SET {COLUMN_SIGS_COLUMN} = ?1 WHERE id = 'a'"),
            [&earlier],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(!all(&a.db, "items").iter().all(verifies));
    forget_the_pass(&a.db);

    let Store { db, fx } = a;
    drop(db);
    let db = Database::open(fx.config.clone()).unwrap();

    let changes = all(&db, "items");
    assert!(changes.iter().all(verifies));
    assert_eq!(hlcs(&db, "items", "a"), before, "under the same clock");
    let resent: Vec<_> = changes
        .iter()
        .filter(|c| c.delivered_at.is_some())
        .collect();
    assert_eq!(resent.len(), 1, "peers refused the earlier signature");
    drop(db);
    let db = Database::open(fx.config.clone()).unwrap();
    assert_eq!(all(&db, "items"), changes, "once");
}

#[test]
fn the_upgrade_renews_held_changes_too() {
    const NOTE: (&str, &str) = ("0002_note", "ALTER TABLE items ADD COLUMN note TEXT;");
    let b = store(GrowingSource::with(&[ITEMS, NOTE]));
    b.db.write(|tx| {
        tx.execute(
            "INSERT INTO items (id, n, note) VALUES ('a', ?1, 'x')",
            params![-0.0_f64],
        )
    })
    .unwrap();
    let source = GrowingSource::with(&[ITEMS]);
    let a = store(source.clone());
    a.db.apply_remote_changes(all(&b.db, "items")).unwrap();
    a.db.with_locked_conn(|conn| {
        let stored: Vec<u8> = conn.query_row(
            &format!("SELECT changes FROM {TABLE_HELD_GROUPS}"),
            [],
            |r| r.get(0),
        )?;
        let mut changes: Vec<ColumnChange> = serde_json::from_slice(&stored).unwrap();
        for change in changes.iter_mut().filter(|c| c.column_name == "n") {
            change.value = JsonValue::from(-0.0);
            change.sig = Some(json!(sign(&earlier_preimage(change, "-0.0"))));
        }
        conn.execute(
            &format!("UPDATE {TABLE_HELD_GROUPS} SET changes = ?1"),
            [serde_json::to_vec(&changes).unwrap()],
        )?;
        Ok(())
    })
    .unwrap();
    forget_the_pass(&a.db);

    source.add(NOTE.0, NOTE.1);
    let Store { db, fx } = a;
    drop(db);
    let db = Database::open(fx.config.clone()).unwrap();

    assert!(db.held_groups().unwrap().is_empty());
    let changes = all(&db, "items");
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(verifies));
}

const MEMBERS: (&str, &str) = (
    "0001_members",
    "CREATE TABLE members (user_id NOT NULL, group_id NOT NULL, role, note TEXT, \
     PRIMARY KEY (user_id, group_id));",
);

fn reopened(store: Store) -> Store {
    forget_the_pass(&store.db);
    let Store { db, fx } = store;
    drop(db);
    let db = Database::open(fx.config.clone()).unwrap();
    Store { db, fx }
}

fn set_sigs(store: &Store, sigs: &JsonValue) {
    store
        .db
        .with_locked_conn(|conn| {
            conn.execute(
                &format!("UPDATE members SET {COLUMN_SIGS_COLUMN} = ?1"),
                [sigs.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn the_upgrade_signs_only_what_was_signed_with_the_sign() {
    let a = store(GrowingSource::with(&[MEMBERS]));
    a.db.write(|tx| {
        tx.execute(
            "INSERT INTO members (user_id, group_id, role, note) VALUES (?1, 7, ?1, 'n')",
            params![-0.0_f64],
        )
    })
    .unwrap();
    let changes = all(&a.db, "members");
    let of = |name: &str| changes.iter().find(|c| c.column_name == name).unwrap();
    assert_eq!(of("role").row_pks, r#"{"user_id":0.0,"group_id":7}"#);
    let mut role = of("role").clone();
    role.row_pks = r#"{"user_id":-0.0,"group_id":7}"#.to_string();
    let forged = sign(b"something else");
    set_sigs(
        &a,
        &json!({ "role": sign(&earlier_preimage(&role, "-0.0")), "note": forged }),
    );
    let a = reopened(a);

    let changes = all(&a.db, "members");
    let of = |name: &str| changes.iter().find(|c| c.column_name == name).unwrap();
    assert!(verifies(of("role")));
    assert!(!verifies(of("note")), "a rejected value stays rejected");
    assert_eq!(of("note").sig, Some(json!(forged)));
}

/// An object is no column value, but a group can be held with one until the
/// schema lets it be read.
#[test]
fn the_upgrade_renews_a_held_change_with_a_negative_zero_inside_its_value() {
    let b = store(GrowingSource::with(&[
        ITEMS,
        ("0002_note", "ALTER TABLE items ADD COLUMN note TEXT;"),
    ]));
    b.write("INSERT INTO items (id, note) VALUES ('a', 'x')");
    let mut changes = all(&b.db, "items");
    for change in &mut changes {
        change.value = json!({ "n": [-0.0] });
        change.sig = Some(json!(sign(&crate::crdt::apply::column_sig_preimage(
            change
        ))));
    }
    let a = store(GrowingSource::with(&[ITEMS]));
    a.db.apply_remote_changes(changes.clone()).unwrap();
    for change in &mut changes {
        change.sig = Some(json!(sign(&earlier_preimage(change, r#"{"n":[-0.0]}"#))));
    }
    a.db.with_locked_conn(|conn| {
        conn.execute(
            &format!("UPDATE {TABLE_HELD_GROUPS} SET changes = ?1"),
            [serde_json::to_vec(&changes).unwrap()],
        )?;
        Ok(())
    })
    .unwrap();
    let a = reopened(a);
    assert_eq!(a.held().len(), 1);
}

#[test]
fn the_upgrade_does_not_vouch_for_held_changes_of_others() {
    let b = super::held_support::store_with(GrowingSource::with(&[MEMBERS]), |config| {
        config.signature_provider = std::sync::Arc::new(TestSigner::new("stranger"));
    });
    b.db.write(|tx| {
        tx.execute(
            "INSERT INTO members (user_id, group_id, role) VALUES ('u', 'g', ?1)",
            params![-0.0_f64],
        )
    })
    .unwrap();
    let a = store(GrowingSource::with(&[MEMBERS]));
    a.db.apply_remote_changes(all(&b.db, "members")).unwrap();
    let held = |a: &Store| -> Vec<u8> {
        a.db.with_locked_conn(|conn| {
            let sql = format!("SELECT changes FROM {TABLE_HELD_GROUPS}");
            Ok(conn.query_row(&sql, [], |r| r.get(0))?)
        })
        .unwrap()
    };
    let before = held(&a);
    let a = reopened(a);
    assert_eq!(held(&a), before);
    assert_eq!(a.count("SELECT COUNT(*) FROM members"), 0);
}
