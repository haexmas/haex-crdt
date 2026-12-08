//! The foreign key check of migrations and schema-mode writes fails only on
//! rows the write leaves without a parent. A row orphaned before, as a sync
//! with foreign keys off can leave one, does not keep a store from opening.

use std::sync::Arc;

use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::params;

use super::super::*;
use super::{source, Fixture};
use crate::db::error::DatabaseError;

const ITEMS: (&str, &str) = (
    "0001_items",
    "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT);",
);
const TAGS: (&str, &str) = (
    "0002_tags",
    "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, \
     item_id TEXT REFERENCES items(id) ON DELETE CASCADE, label TEXT);",
);
const NOTES: (&str, &str) = (
    "0003_notes",
    "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, body TEXT);",
);
const LINKS: (&str, &str) = (
    "0002_links",
    "CREATE TABLE links (
         id TEXT PRIMARY KEY NOT NULL,
         from_id TEXT REFERENCES items(id),
         to_id TEXT REFERENCES items(id)
     );",
);

/// A store whose `tags` holds one row without a parent.
fn store_with_an_orphan() -> Fixture {
    let fx = Fixture::with_source(source(&[ITEMS, TAGS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.with_locked_conn(|conn| {
        conn.execute("PRAGMA foreign_keys = OFF", [])?;
        conn.execute("INSERT INTO tags (id, item_id) VALUES ('t1', 'gone')", [])?;
        conn.execute("PRAGMA foreign_keys = ON", [])?;
        Ok(())
    })
    .unwrap();
    fx
}

fn reopen_with(
    fx: &Fixture,
    migrations: &[(&'static str, &'static str)],
) -> crate::Result<Database> {
    Database::open(DatabaseConfig {
        create_if_missing: false,
        migration_source: source(migrations),
        ..fx.config.clone()
    })
}

fn tags(db: &Database) -> i64 {
    db.with_locked_conn(|conn| {
        conn.query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))
            .map_err(crate::Error::from)
    })
    .unwrap()
}

fn assert_fk_failure(err: crate::Error, table: &str) {
    assert!(
        matches!(
            &err,
            crate::Error::Database(DatabaseError::ForeignKeyCheckFailed { tables })
                if tables == &[table.to_string()]
        ),
        "got {err:?}"
    );
}

#[test]
fn a_row_orphaned_before_does_not_fail_a_later_migration() {
    let fx = store_with_an_orphan();

    let db = reopen_with(&fx, &[ITEMS, TAGS, NOTES]).expect("the store opens");

    assert_eq!(tags(&db), 1, "the orphaned row stays as it was");
}

#[test]
fn a_migration_that_orphans_another_row_still_fails() {
    let fx = store_with_an_orphan();

    let err = reopen_with(
        &fx,
        &[
            ITEMS,
            TAGS,
            (
                "0003_orphan",
                "INSERT INTO tags (id, item_id) VALUES ('t2', 'missing');",
            ),
        ],
    )
    .err()
    .expect("open must fail");

    assert_fk_failure(err, "tags");
}

#[test]
fn violations_of_distinct_foreign_keys_to_the_same_parent_do_not_offset() {
    let fx = Fixture::with_source(source(&[ITEMS, LINKS]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.with_locked_conn(|conn| {
        conn.execute("PRAGMA foreign_keys = OFF", [])?;
        conn.execute("INSERT INTO links (id, from_id) VALUES ('l1', 'gone')", [])?;
        conn.execute("PRAGMA foreign_keys = ON", [])?;
        Ok(())
    })
    .unwrap();
    drop(db);

    let err = reopen_with(
        &fx,
        &[
            ITEMS,
            LINKS,
            (
                "0003_replace_orphan",
                "INSERT INTO items (id) VALUES ('gone');
--> statement-breakpoint
                 INSERT INTO links (id, to_id) VALUES ('l2', 'missing');",
            ),
        ],
    )
    .err()
    .expect("the new violation is on a different foreign key and must fail");

    assert_fk_failure(err, "links");
}

#[test]
fn foreign_keys_to_distinct_parent_columns_do_not_offset() {
    let items = (
        "0001_items",
        "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, title TEXT UNIQUE);",
    );
    let links = (
        "0002_links",
        "CREATE TABLE links (id TEXT PRIMARY KEY NOT NULL, ref TEXT REFERENCES items(id));",
    );
    let fx = Fixture::with_source(source(&[items, links]));
    let db = Database::open(fx.config.clone()).unwrap();
    db.with_locked_conn(|conn| {
        conn.execute("PRAGMA foreign_keys = OFF", [])?;
        conn.execute(
            "INSERT INTO links (id, ref) VALUES ('l1', 'gone1'), ('l2', 'gone2')",
            [],
        )?;
        conn.execute("PRAGMA foreign_keys = ON", [])?;
        Ok(())
    })
    .unwrap();
    drop(db);

    let err = reopen_with(
        &fx,
        &[
            items,
            links,
            (
                "0003_rebuild_links",
                "CREATE TABLE __new_links (id TEXT PRIMARY KEY NOT NULL, ref TEXT REFERENCES items(title));
--> statement-breakpoint
INSERT INTO __new_links (id, ref) SELECT id, ref FROM links WHERE id = 'l1';
--> statement-breakpoint
INSERT INTO __new_links (id, ref) VALUES ('l3', 'missing');
--> statement-breakpoint
DROP TABLE links;
--> statement-breakpoint
ALTER TABLE __new_links RENAME TO links;",
            ),
        ],
    )
    .err()
    .expect("a new violation on a different parent column must fail");

    assert_fk_failure(err, "links");
}

#[test]
fn a_rebuild_that_adds_a_foreign_key_to_a_table_with_an_orphan_passes() {
    let fx = store_with_an_orphan();

    // SQLite numbers foreign keys by their place in the definition: the new
    // one renumbers the foreign key the orphan violates.
    let db = reopen_with(
        &fx,
        &[
            ITEMS,
            TAGS,
            NOTES,
            (
                "0004_tag_notes",
                "CREATE TABLE __new_tags (id TEXT PRIMARY KEY NOT NULL, \
                 item_id TEXT REFERENCES items(id) ON DELETE CASCADE, label TEXT, \
                 note_id TEXT REFERENCES notes(id));
--> statement-breakpoint
INSERT INTO __new_tags (id, item_id, label) SELECT id, item_id, label FROM tags;
--> statement-breakpoint
DROP TABLE tags;
--> statement-breakpoint
ALTER TABLE __new_tags RENAME TO tags;",
            ),
        ],
    )
    .expect("the rebuild applies");

    assert_eq!(tags(&db), 1);
}

#[test]
fn adding_a_duplicate_foreign_key_does_not_count_an_existing_orphan_twice() {
    let fx = store_with_an_orphan();

    let db = reopen_with(
        &fx,
        &[
            ITEMS,
            TAGS,
            (
                "0003_duplicate_tag_foreign_key",
                "CREATE TABLE __new_tags (id TEXT PRIMARY KEY NOT NULL, \
                 item_id TEXT REFERENCES items(id) ON DELETE CASCADE, label TEXT, \
                 CONSTRAINT duplicate_item_id FOREIGN KEY(item_id) REFERENCES items(id) ON DELETE CASCADE);
--> statement-breakpoint
INSERT INTO __new_tags (id, item_id, label) SELECT id, item_id, label FROM tags;
--> statement-breakpoint
DROP TABLE tags;
--> statement-breakpoint
ALTER TABLE __new_tags RENAME TO tags;",
            ),
        ],
    )
    .expect("an equivalent constraint does not make the preexisting orphan new");

    assert_eq!(tags(&db), 1);
}

#[test]
fn rebuilding_a_table_that_holds_an_orphan_passes() {
    let fx = store_with_an_orphan();

    // Drizzle's rebuild copies the rows under new row ids.
    let db = reopen_with(
        &fx,
        &[
            ITEMS,
            TAGS,
            (
                "0003_rebuild_tags",
                "CREATE TABLE __new_tags (id TEXT PRIMARY KEY NOT NULL, \
                 item_id TEXT REFERENCES items(id) ON DELETE CASCADE, label TEXT, extra TEXT);
--> statement-breakpoint
INSERT INTO __new_tags (id, item_id, label) SELECT id, item_id, label FROM tags;
--> statement-breakpoint
DROP TABLE tags;
--> statement-breakpoint
ALTER TABLE __new_tags RENAME TO tags;",
            ),
        ],
    )
    .expect("the rebuild applies");

    assert_eq!(tags(&db), 1);
}

fn schema_write(db: &Database, sql: &str) -> crate::Result<()> {
    let guard = SqlGuard {
        authorizer: Arc::new(|_: &AuthContext<'_>| Authorization::Allow),
        progress: None,
        max_value_bytes: None,
    };
    let options = GuardedWriteOptions {
        schema_mode: true,
        local: false,
    };
    db.write_guarded_with(&guard, options, |tx| {
        tx.execute(sql, params![])?;
        Ok(())
    })
}

#[test]
fn a_schema_mode_write_fails_only_on_a_row_it_orphans() {
    let fx = store_with_an_orphan();
    let db = reopen_with(&fx, &[ITEMS, TAGS]).unwrap();

    schema_write(&db, "CREATE TABLE extra (id TEXT PRIMARY KEY NOT NULL)")
        .expect("an orphan from before does not fail the write");

    let err = schema_write(
        &db,
        "INSERT INTO tags (id, item_id) VALUES ('t3', 'missing')",
    )
    .unwrap_err();
    assert_fk_failure(err, "tags");
    assert_eq!(tags(&db), 1, "the write rolled back");
}
