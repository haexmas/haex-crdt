//! Held values of a column a schema change drops, adds again or rebuilds
//! (spec 014, US1).

use std::sync::Arc;

use super::super::*;
use super::dropped_columns_sync::{all, Changing, Route, ADD, DROP, ITEMS, REBUILD, ROUTES};
use super::held_support::{flat, store, store_with, GrowingSource};
use super::resend_support::verifies;

#[test]
fn a_column_replaced_in_one_change_does_not_get_the_held_value_of_the_old_one() {
    const NOTE: &str = "ALTER TABLE items ADD COLUMN note TEXT";
    let b = store(GrowingSource::with(&[ITEMS, ("0002_note", NOTE)]));
    b.write("INSERT INTO items (id, body, extra, note) VALUES ('a', 'b', 'x', 'n')");
    for route in ROUTES {
        for rebuilt in [false, true] {
            if rebuilt && matches!(route, Route::SchemaWrite | Route::PlainWrite) {
                continue;
            }
            let drop = if rebuilt { &REBUILD[..] } else { &[DROP] };
            let mut a = Changing::new(route);
            a.get().db.apply_remote_changes(all(&b)).unwrap();
            assert_eq!(a.get().held().len(), 1);
            a.change(&[drop, &[ADD, NOTE]].concat());
            assert!(a.get().held().is_empty(), "{route:?}");
            assert_eq!(a.get().text("SELECT note FROM items"), Some("n".into()));
            assert_eq!(a.extra(), None, "{route:?} {rebuilt}");
        }
    }
}

struct ScopePerTable;

impl HoldPolicy for ScopePerTable {
    fn scope(&self, table_name: &str) -> Option<String> {
        Some(table_name.to_string())
    }
}

#[test]
fn a_held_group_moves_to_the_scope_of_what_a_drop_left_of_it() {
    const LATER: (&str, &str) = ("0002_later", "ALTER TABLE later ADD COLUMN note TEXT");
    const TABLES: (&str, &str) = (
        "0001_tables",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, extra TEXT);\n\
         --> statement-breakpoint\n\
         CREATE TABLE later (id TEXT PRIMARY KEY NOT NULL);",
    );
    let b = store(GrowingSource::with(&[TABLES, LATER]));
    b.db.write(|tx| {
        tx.execute("INSERT INTO items (id, extra) VALUES ('a', 'x')", &[])?;
        tx.execute("INSERT INTO later (id, note) VALUES ('a', 'n')", &[])
    })
    .unwrap();
    let a = store_with(GrowingSource::with(&[TABLES]), |config| {
        config.hold_policy = Arc::new(ScopePerTable);
    });
    a.db.apply_remote_changes(flat(&b.groups(&["items", "later"])))
        .unwrap();
    assert_eq!(a.held()[0].scope.as_deref(), Some("items"));
    a.write(DROP);
    assert_eq!(a.held()[0].scope.as_deref(), Some("later"));
}

#[test]
fn a_rebuild_that_adds_the_column_to_the_new_table_keeps_its_held_value() {
    const NOTE: &str = "ALTER TABLE items ADD COLUMN note TEXT";
    const META: &str = "haex_hlc_no_sync, haex_column_hlcs_no_sync, haex_column_sigs_no_sync";
    let b = store(GrowingSource::with(&[ITEMS, ("0002_note", NOTE)]));
    b.write("INSERT INTO items (id, body, extra, note) VALUES ('a', 'b', 'x', 'n')");
    let copy = |to: &str, from: &str| {
        format!(
            "INSERT INTO {to} (id, body, extra, {META}) SELECT id, body, extra, {META} FROM {from}"
        )
    };
    let (into_new, from_old) = (copy("items_new", "items"), copy("items", "items_old"));
    let built_beside = [
        "CREATE TABLE items_new (id TEXT PRIMARY KEY NOT NULL, body TEXT)",
        "ALTER TABLE items_new ADD COLUMN extra TEXT",
        &into_new,
        "DROP TABLE items",
        "ALTER TABLE items_new RENAME TO items",
    ];
    let moved_away = [
        "ALTER TABLE items RENAME TO items_old",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, body TEXT)",
        "ALTER TABLE items ADD COLUMN extra TEXT",
        &from_old,
        "DROP TABLE items_old",
    ];
    for route in [Route::MigrationOnOpen, Route::MigrationApplied] {
        for rebuild in [built_beside, moved_away] {
            let mut a = Changing::new(route);
            a.get().db.apply_remote_changes(all(&b)).unwrap();
            assert_eq!(a.get().held().len(), 1);
            a.change(&rebuild);
            a.change(&[NOTE]);
            assert!(a.get().held().is_empty(), "{route:?}");
            assert_eq!(a.extra().as_deref(), Some("x"), "{route:?}: {}", rebuild[0]);
        }
    }
}

#[test]
fn a_column_added_and_dropped_in_one_change_holds_nothing() {
    const NOTE: &str = "ALTER TABLE items ADD COLUMN note TEXT";
    let b = store(GrowingSource::with(&[ITEMS, ("0002_note", NOTE)]));
    b.write("INSERT INTO items (id, body, extra, note) VALUES ('a', 'b', 'x', 'n')");
    for route in ROUTES {
        let mut a = Changing::new(route);
        a.get().db.apply_remote_changes(all(&b)).unwrap();
        assert_eq!(a.get().held().len(), 1);
        a.change(&[NOTE, "ALTER TABLE items DROP COLUMN note"]);
        assert!(a.get().held().is_empty(), "{route:?}");
        assert_eq!(a.extra().as_deref(), Some("x"), "{route:?}");
        let mut late = all(&b);
        late.retain(|c| c.column_name == "note");
        let outcome = a.get().db.apply_remote_changes(late).unwrap();
        assert_eq!(outcome.report.skipped_dropped_column, 1, "{route:?}");
    }
}

#[test]
fn a_column_replaced_by_one_in_another_letter_case_keeps_the_new_records() {
    for route in ROUTES {
        let mut a = Changing::new(route);
        a.get()
            .write("INSERT INTO items (id, body, extra) VALUES ('a', 'b', 'x')");
        a.change(&[DROP, "ALTER TABLE items ADD COLUMN EXTRA TEXT DEFAULT 'n'"]);
        let changes = all(a.get());
        let extra = changes.iter().find(|c| c.column_name == "EXTRA").unwrap();
        assert_eq!(extra.hlc_timestamp, "0/1", "{route:?}");
        assert!(changes.iter().all(verifies), "{route:?}");
    }
}
