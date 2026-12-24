//! A column a migration adds to rows that already exist must not carry the
//! row's newer HLC: its default would then beat a real edit a peer made to the
//! same column (review finding "adding a column can overwrite a peer edit").

use super::super::*;
use super::{source, Fixture};

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const ADD_STATUS: (&str, &str) = (
    "0002_status",
    "ALTER TABLE items ADD COLUMN status TEXT DEFAULT 'draft';",
);

fn sync(from: &Database, to: &Database) {
    let changes = from
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();
    to.apply_remote_changes(changes).unwrap();
}

fn status(db: &Database) -> Option<String> {
    db.with_locked_conn(|conn| {
        conn.query_row("SELECT status FROM items WHERE id = 'r1'", [], |r| r.get(0))
            .map_err(crate::Error::from)
    })
    .unwrap()
}

fn reopen_with_status_column(fx: &Fixture) -> Database {
    Database::open(DatabaseConfig {
        create_if_missing: false,
        migration_source: source(&[ITEMS, ADD_STATUS]),
        ..fx.config.clone()
    })
    .unwrap()
}

#[test]
fn a_default_a_migration_adds_does_not_overwrite_a_peer_edit() {
    let fa = Fixture::with_source(source(&[ITEMS]));
    let fb = Fixture::with_source(source(&[ITEMS]));
    let a = Database::open(fa.config.clone()).unwrap();
    let b = Database::open(fb.config.clone()).unwrap();
    a.write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('r1', 't')", &[]))
        .unwrap();
    sync(&a, &b);
    drop((a, b));

    // Both replicas run the same migration: every existing row gets
    // `status = 'draft'`.
    let a = reopen_with_status_column(&fa);
    let b = reopen_with_status_column(&fb);
    assert_eq!(status(&a).as_deref(), Some("draft"));
    assert_eq!(status(&b).as_deref(), Some("draft"));

    // B edits the new column, then A edits an unrelated one. A's row HLC is
    // now newer than B's edit.
    b.write(|tx| tx.execute("UPDATE items SET status = 'published' WHERE id = 'r1'", &[]))
        .unwrap();
    a.write(|tx| tx.execute("UPDATE items SET title = 'edited' WHERE id = 'r1'", &[]))
        .unwrap();

    sync(&a, &b);

    assert_eq!(
        status(&b).as_deref(),
        Some("published"),
        "A's stale default must lose to B's real edit"
    );
    let title: String = b
        .with_locked_conn(|conn| {
            conn.query_row("SELECT title FROM items WHERE id = 'r1'", [], |r| r.get(0))
                .map_err(crate::Error::from)
        })
        .unwrap();
    assert_eq!(title, "edited", "the unrelated edit still arrives");
}

#[test]
fn a_value_a_migration_backfills_on_open_reaches_a_new_store() {
    const ADD_SLUG: (&str, &str) = (
        "0002_slug",
        "ALTER TABLE items ADD COLUMN slug TEXT;\n--> statement-breakpoint\n\
         UPDATE items SET slug = lower(title);",
    );
    let fa = Fixture::with_source(source(&[ITEMS]));
    Database::open(fa.config.clone())
        .unwrap()
        .write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('r1', 'T')", &[]))
        .unwrap();
    let a = Database::open(DatabaseConfig {
        migration_source: source(&[ITEMS, ADD_SLUG]),
        ..fa.config.clone()
    })
    .unwrap();
    let fb = Fixture::with_source(source(&[ITEMS, ADD_SLUG]));
    let b = Database::open(fb.config.clone()).unwrap();

    sync(&a, &b);

    let slug: Option<String> = b
        .with_locked_conn(|conn| {
            conn.query_row("SELECT slug FROM items WHERE id = 'r1'", [], |r| r.get(0))
                .map_err(crate::Error::from)
        })
        .unwrap();
    assert_eq!(slug.as_deref(), Some("t"));
}

#[test]
fn a_later_migration_backfilling_an_added_column_on_open_signs_the_value() {
    const ADD_SLUG: (&str, &str) = ("0002_slug", "ALTER TABLE items ADD COLUMN slug TEXT;");
    const FILL: (&str, &str) = ("0003_fill", "UPDATE items SET slug = lower(title);");
    let fa = Fixture::with_source(source(&[ITEMS]));
    Database::open(fa.config.clone())
        .unwrap()
        .write(|tx| tx.execute("INSERT INTO items (id, title) VALUES ('r1', 'T')", &[]))
        .unwrap();
    let a = Database::open(DatabaseConfig {
        migration_source: source(&[ITEMS, ADD_SLUG, FILL]),
        ..fa.config.clone()
    })
    .unwrap();

    let changes = a
        .scan_table_for_local_changes("items", None, ScanFilters::default())
        .unwrap();

    let slug = changes.iter().find(|c| c.column_name == "slug").unwrap();
    assert_eq!(slug.value, "t");
    assert!(changes.iter().all(super::resend_support::verifies));
}
