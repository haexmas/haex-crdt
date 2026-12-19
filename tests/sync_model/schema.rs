//! The consumer schema the model syncs, and the state compared across
//! stores.
//!
//! - `notes`: nullable columns and a `UNIQUE` `slug`.
//! - `tags`: a NOT NULL `note_id` referencing a note with `ON DELETE
//!   CASCADE`, so a deleted note takes its tags along locally while a peer
//!   applies with foreign keys off.
//! - `attachments`: a BLOB primary key, an `owner` two stores may set
//!   apart for one key, and a BLOB value that can be empty, which is not
//!   the same as NULL.
//! - `note_tags`: a join table keyed by the note and the tag it joins, both
//!   foreign keys with `ON DELETE CASCADE`, and a nullable `label`.

use haex_crdt::rusqlite::types::Value;
use haex_crdt::rusqlite::Row;

/// The consumer migrations, one statement each.
pub const MIGRATIONS: [(&str, &str); 4] = [
    (
        "0001_notes",
        "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT, n INTEGER, \
         slug TEXT UNIQUE);",
    ),
    (
        "0002_tags",
        "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, \
         note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, label TEXT NOT NULL);",
    ),
    (
        "0003_attachments",
        "CREATE TABLE attachments (hash BLOB PRIMARY KEY NOT NULL, owner TEXT NOT NULL, \
         body BLOB, size INTEGER);",
    ),
    (
        "0004_note_tags",
        "CREATE TABLE note_tags (\
         note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE, \
         tag_id TEXT NOT NULL REFERENCES tags(id) ON DELETE CASCADE, \
         label TEXT, PRIMARY KEY (note_id, tag_id));",
    ),
];

/// Every synced table with the query that reads all its rows in a fixed
/// order.
pub const TABLES: [(&str, &str); 4] = [
    ("notes", "SELECT id, title, n, slug FROM notes ORDER BY id"),
    ("tags", "SELECT id, note_id, label FROM tags ORDER BY id"),
    (
        "attachments",
        "SELECT hash, owner, body, size FROM attachments ORDER BY hash",
    ),
    (
        "note_tags",
        "SELECT note_id, tag_id, label FROM note_tags ORDER BY note_id, tag_id",
    ),
];

/// Everything a store holds: per table, its rows as SQLite values, so a
/// BLOB, an empty BLOB, TEXT and NULL all stay apart.
#[derive(Debug, Clone, PartialEq)]
pub struct State(pub Vec<(&'static str, Vec<Vec<Value>>)>);

/// Reads every column of a row of one of [`TABLES`]' queries.
pub fn values(row: &Row<'_>) -> haex_crdt::rusqlite::Result<Vec<Value>> {
    (0..row.as_ref().column_count())
        .map(|index| row.get(index))
        .collect()
}
