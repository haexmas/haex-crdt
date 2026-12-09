//! CRDT trigger installer.
//!
//! Ported from `haex-vault`'s `src-tauri/src/crdt/trigger.rs`, trimmed to the
//! CRDT-generic surface: INSERT/UPDATE/DELETE triggers that populate the
//! per-column HLC map, append delete-events to [`DELETED_ROWS_TABLE`], and
//! mark dirty tables in [`crate::table_names::TABLE_CRDT_DIRTY_TABLES`] so
//! the scanner picks them up on the next sync cycle. Their SQL lives in
//! `sql.rs`.
//!
//! Business tables carry no soft-delete column. Deletes are hard-deletes on
//! the source row plus one event row in [`DELETED_ROWS_TABLE`] — see the
//! BEFORE-DELETE trigger. Inserting the row again removes its event row:
//! the live row supersedes it — see the AFTER-INSERT trigger.
//!
//! Haex-vault-specific concerns (shared-space register cascade, per-space
//! delete-log fanout, MLS-specific skip lists, consumer-schema column
//! conventions like `last_push_hlc_timestamp` / `updated_at`) are **not**
//! ported here — extraction plan §3 keeps sync-transport features in
//! `haex-vault`, and consumer-schema opinions belong to the consumer.

use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
};
use rusqlite::{Connection, Result as RusqliteResult, Row, Transaction};
use serde::Serialize;
use thiserror::Error;

/// Prefix of every trigger the crate installs.
const CRDT_TRIGGER_PREFIX: &str = "z_dirty_";

/// Whether `name` is one of the triggers the crate installs.
pub(crate) fn is_crdt_trigger(name: &str) -> bool {
    name.get(..CRDT_TRIGGER_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(CRDT_TRIGGER_PREFIX))
}

const INSERT_TRIGGER_TPL: &str = "z_dirty_{TABLE_NAME}_insert";
const UPDATE_TRIGGER_TPL: &str = "z_dirty_{TABLE_NAME}_update";
const DELETE_TRIGGER_TPL: &str = "z_dirty_{TABLE_NAME}_delete";

#[derive(Debug, Error)]
/// Errors encountered while inspecting a table or installing its CRDT triggers.
pub enum CrdtSetupError {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("table '{table_name}' is missing the required hlc column '{column_name}'")]
    HlcColumnMissing {
        table_name: String,
        column_name: String,
    },

    #[error("table '{table_name}' has no primary key")]
    PrimaryKeyMissing { table_name: String },

    /// The primary key spans more than one column. A synced table keys its
    /// rows by one column holding an id without user data: keys travel
    /// unencrypted, so a sync server could read them. Natural keys belong
    /// in a `UNIQUE` index.
    #[error(
        "table '{table_name}' has a primary key of several columns ({columns}); \
         key it by one id column and enforce the rest with a UNIQUE index"
    )]
    PrimaryKeyComposite { table_name: String, columns: String },

    /// The primary-key column is also a foreign key. Keys travel
    /// unencrypted, so a key that refers to another row would show a sync
    /// server how rows relate.
    #[error(
        "primary-key column '{column_name}' of table '{table_name}' is a foreign key; \
         key the table by its own id and keep the reference in another column"
    )]
    PrimaryKeyForeignKey {
        table_name: String,
        column_name: String,
    },

    /// A primary-key column admits `NULL`. SQLite allows that in a table
    /// with a rowid unless the column is declared `NOT NULL` (or is the
    /// table's `INTEGER PRIMARY KEY`), but a key holding `NULL` names no
    /// single row, so such a row could neither be signed nor synced.
    #[error(
        "primary-key column '{column_name}' of table '{table_name}' admits NULL; \
         declare it NOT NULL"
    )]
    PrimaryKeyNullable {
        table_name: String,
        column_name: String,
    },

    /// A table column name would be unsafe to interpolate into trigger SQL.
    #[error("column '{name}' is not a safe SQL identifier")]
    UnsafeIdentifier { name: String },
}

#[derive(Debug, Serialize)]
/// Outcome of attempting to install CRDT triggers for a table.
pub enum TriggerSetupResult {
    /// The table was found and the requested triggers were installed.
    Success,
    /// No table with the requested name exists.
    TableNotFound,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
/// Schema metadata used to derive CRDT trigger expressions.
pub struct ColumnInfo {
    /// Column name as reported by SQLite.
    pub name: String,
    #[serde(rename = "type")]
    /// Declared SQLite column type.
    pub column_type: String,
    /// Whether SQLite marks this column as part of the primary key.
    pub is_pk: bool,
}

impl ColumnInfo {
    /// Reads a column description from a `PRAGMA table_info` result row.
    pub fn from_row(row: &Row) -> RusqliteResult<Self> {
        Ok(ColumnInfo {
            name: row.get("name")?,
            column_type: row.get("type")?,
            is_pk: row.get::<_, i64>("pk")? > 0,
        })
    }
}

/// Returns whether `name` can safely be interpolated into generated SQL.
pub fn is_safe_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// Installs CRDT triggers (INSERT / UPDATE / BEFORE-DELETE) on `table_name`.
///
/// The table must already carry the three CRDT metadata columns (see
/// [`ensure_crdt_columns`]) and have at least one primary-key column.
///
/// # Column skip rule (D-4, revised)
///
/// One suffix, defined in [`crate::crdt::columns`]: `_no_sync` — never
/// shipped, and therefore not tracked either. A column that cannot travel
/// must not advance the row's CRDT bookkeeping, or a write to it would mark
/// the row dirty and queue a sync round for a change that can never leave.
/// Consumers who want a column tracked simply do not name it with the
/// suffix.
///
/// The three structural CRDT metadata columns ([`HLC_TIMESTAMP_COLUMN`],
/// [`COLUMN_HLCS_COLUMN`], [`COLUMN_SIGS_COLUMN`]) carry the suffix too, so
/// the same rule catches them — no hardcoded exemption here, and none in
/// [`crate::crdt::scanner::scan_table_for_local_changes`] either, which
/// applies the identical predicate to decide what ships.
///
/// Primary-key columns are also skipped.
///
/// The table must be keyed by one column that is not a foreign key and
/// admits no `NULL`: keys travel unencrypted, so they hold an id, never
/// user data or a reference to another row, and a `NULL` names no row.
///
/// The BEFORE-DELETE trigger records the delete as an event row in
/// [`DELETED_ROWS_TABLE`] on every hard-delete; that table itself is exempt
/// (a self-referencing DELETE trigger would loop on cleanup).
pub fn setup_triggers_for_table(
    tx: &Transaction,
    table_name: &str,
    recreate: bool,
) -> Result<TriggerSetupResult, CrdtSetupError> {
    let columns = get_table_schema(tx, table_name)?;

    if columns.is_empty() {
        return Ok(TriggerSetupResult::TableNotFound);
    }

    if !columns.iter().any(|c| c.name == HLC_TIMESTAMP_COLUMN) {
        return Err(CrdtSetupError::HlcColumnMissing {
            table_name: table_name.to_string(),
            column_name: HLC_TIMESTAMP_COLUMN.to_string(),
        });
    }

    let pks = check_primary_key(tx, table_name, &columns)?;

    // D-4 (revised): skip PKs and `_no_sync` columns — a column that never
    // ships must not advance the row's bookkeeping either, or writing it
    // would mark the row dirty for a change that can never travel. The three
    // structural CRDT metadata columns carry the suffix, so this catches
    // them without a separate exemption. Same predicate as the scanner's
    // `partition_columns`, deliberately: what fires a trigger and what ships
    // are now one question.
    let cols_to_track: Vec<String> = columns
        .iter()
        .filter(|c| !c.is_pk && !c.name.ends_with("_no_sync"))
        .map(|c| c.name.clone())
        .collect();

    for column_name in pks.iter().chain(cols_to_track.iter()) {
        if !is_safe_identifier(column_name) {
            return Err(CrdtSetupError::UnsafeIdentifier {
                name: column_name.clone(),
            });
        }
    }

    let insert_trigger_sql = generate_insert_trigger_sql(table_name, &cols_to_track, &pks);
    let update_trigger_sql = generate_update_trigger_sql(table_name, &cols_to_track, &pks);

    if recreate {
        drop_triggers_for_table(tx, table_name)?;
    }

    tx.execute_batch(&insert_trigger_sql)?;
    tx.execute_batch(&update_trigger_sql)?;

    if table_name != DELETED_ROWS_TABLE {
        let delete_trigger_sql = generate_delete_trigger_sql(table_name, &pks);
        tx.execute_batch(&delete_trigger_sql)?;
    }

    Ok(TriggerSetupResult::Success)
}

/// Checks that `table_name`, with the columns `columns`, is keyed by one
/// column that is no foreign key and admits no `NULL`, and returns the
/// key's name. Keys travel unencrypted, so they hold an id, never user
/// data or a reference to another row; a `NULL` names no row. Runs at every
/// trigger setup and, through
/// [`crate::db::init::ensure_triggers_for_all_tables`], on every open.
pub(crate) fn check_primary_key(
    conn: &Connection,
    table_name: &str,
    columns: &[ColumnInfo],
) -> Result<Vec<String>, CrdtSetupError> {
    let pks: Vec<String> = columns
        .iter()
        .filter(|c| c.is_pk)
        .map(|c| c.name.clone())
        .collect();
    match pks.as_slice() {
        [] => Err(CrdtSetupError::PrimaryKeyMissing {
            table_name: table_name.to_string(),
        }),
        [key] => {
            if is_foreign_key(conn, table_name, key)? {
                return Err(CrdtSetupError::PrimaryKeyForeignKey {
                    table_name: table_name.to_string(),
                    column_name: key.clone(),
                });
            }
            if key_admits_null(conn, table_name, key)? {
                return Err(CrdtSetupError::PrimaryKeyNullable {
                    table_name: table_name.to_string(),
                    column_name: key.clone(),
                });
            }
            Ok(pks)
        }
        _ => Err(CrdtSetupError::PrimaryKeyComposite {
            table_name: table_name.to_string(),
            columns: pks.join(", "),
        }),
    }
}

/// Whether `column` of `table_name` is part of a foreign key.
fn is_foreign_key(conn: &Connection, table_name: &str, column: &str) -> RusqliteResult<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_foreign_key_list(?1) WHERE \"from\" = ?2)",
        [table_name, column],
        |r| r.get(0),
    )
}

/// Whether the key column `key` of `table_name` admits `NULL`. A `WITHOUT
/// ROWID` table refuses `NULL` in its key, and so does an alias of the
/// rowid: an `INTEGER PRIMARY KEY` that SQLite keys the table by, so it
/// builds no index for it. `INTEGER PRIMARY KEY DESC` is no alias and gets
/// one. Any other key column must be declared `NOT NULL`.
fn key_admits_null(conn: &Connection, table_name: &str, key: &str) -> RusqliteResult<bool> {
    conn.query_row(
        "SELECT NOT (\
           COALESCE((SELECT wr FROM pragma_table_list \
                     WHERE schema = 'main' AND name = ?1), 0) \
           OR (SELECT \"notnull\" FROM pragma_table_info(?1) WHERE name = ?2) \
           OR ((SELECT upper(type) FROM pragma_table_info(?1) WHERE name = ?2) = 'INTEGER' \
               AND NOT EXISTS (SELECT 1 FROM pragma_index_list(?1) WHERE origin = 'pk')))",
        [table_name, key],
        |r| r.get(0),
    )
}

/// Returns SQLite's column metadata for `table_name`.
pub fn get_table_schema(conn: &Connection, table_name: &str) -> RusqliteResult<Vec<ColumnInfo>> {
    if !is_safe_identifier(table_name) {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "Invalid or unsafe table name provided: {table_name}"
        )));
    }

    let sql = format!("PRAGMA table_info(\"{table_name}\");");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], ColumnInfo::from_row)?;
    rows.collect()
}

/// Drops all CRDT trigger names associated with `table_name` if they exist.
pub fn drop_triggers_for_table(tx: &Transaction, table_name: &str) -> Result<(), CrdtSetupError> {
    if !is_safe_identifier(table_name) {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "Invalid or unsafe table name provided: {table_name}"
        ))
        .into());
    }

    let drop_insert = drop_trigger_sql(&INSERT_TRIGGER_TPL.replace("{TABLE_NAME}", table_name));
    let drop_update = drop_trigger_sql(&UPDATE_TRIGGER_TPL.replace("{TABLE_NAME}", table_name));
    let drop_delete = drop_trigger_sql(&DELETE_TRIGGER_TPL.replace("{TABLE_NAME}", table_name));

    let sql_batch = format!("{drop_insert}\n{drop_update}\n{drop_delete}");
    tx.execute_batch(&sql_batch)?;
    Ok(())
}

/// Drops the CRDT triggers on `table_name` that were made for another table:
/// a rename carried them along, and they still sign and log their writes
/// under the old name. Returns whether there were any.
pub(crate) fn drop_misplaced_triggers(
    tx: &Transaction,
    table_name: &str,
) -> rusqlite::Result<bool> {
    let misplaced = misplaced_triggers(tx, table_name)?;
    for trigger in &misplaced {
        tx.execute_batch(&drop_trigger_sql(trigger))?;
    }
    Ok(!misplaced.is_empty())
}

/// Whether `table_name` carries any CRDT trigger created for another table.
pub(crate) fn has_misplaced_triggers(
    conn: &Connection,
    table_name: &str,
) -> rusqlite::Result<bool> {
    Ok(!misplaced_triggers(conn, table_name)?.is_empty())
}

/// Whether `table_name` carries no CRDT trigger at all: a migration created
/// it, or dropped and rebuilt it, since the store last set up its triggers.
pub(crate) fn has_no_crdt_triggers(conn: &Connection, table_name: &str) -> rusqlite::Result<bool> {
    let names = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1")?
        .query_map([table_name], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(!names.iter().any(|name| is_crdt_trigger(name)))
}

fn misplaced_triggers(conn: &Connection, table_name: &str) -> rusqlite::Result<Vec<String>> {
    let own = [INSERT_TRIGGER_TPL, UPDATE_TRIGGER_TPL, DELETE_TRIGGER_TPL]
        .map(|template| template.replace("{TABLE_NAME}", table_name));
    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?1")?
        .query_map([table_name], |row| row.get::<_, String>(0))?
        .filter(|name| {
            name.as_ref()
                .map_or(true, |name| is_crdt_trigger(name) && !own.contains(name))
        })
        .collect()
}

/// Adds the three CRDT metadata columns to `table_name` if any are missing.
/// Returns `true` when a column was added.
pub fn ensure_crdt_columns(tx: &Transaction, table_name: &str) -> Result<bool, CrdtSetupError> {
    let columns = get_table_schema(tx, table_name)?;

    if columns.is_empty() {
        return Ok(false);
    }

    let has_hlc = columns.iter().any(|c| c.name == HLC_TIMESTAMP_COLUMN);
    let has_column_hlcs = columns.iter().any(|c| c.name == COLUMN_HLCS_COLUMN);
    let has_column_sigs = columns.iter().any(|c| c.name == COLUMN_SIGS_COLUMN);

    let mut added_any = false;

    if !has_hlc {
        tx.execute(
            &format!("ALTER TABLE \"{table_name}\" ADD COLUMN \"{HLC_TIMESTAMP_COLUMN}\" TEXT"),
            [],
        )?;
        added_any = true;
    }

    if !has_column_hlcs {
        tx.execute(
            &format!(
                "ALTER TABLE \"{table_name}\" ADD COLUMN \"{COLUMN_HLCS_COLUMN}\" TEXT NOT NULL DEFAULT '{{}}'"
            ),
            [],
        )?;
        added_any = true;
    }

    if !has_column_sigs {
        tx.execute(
            &format!(
                "ALTER TABLE \"{table_name}\" ADD COLUMN \"{COLUMN_SIGS_COLUMN}\" TEXT NOT NULL DEFAULT '{{}}'"
            ),
            [],
        )?;
        added_any = true;
    }

    Ok(added_any)
}

/// Combines [`ensure_crdt_columns`] and [`setup_triggers_for_table`], installing
/// any missing trigger from the required set. The delete-event log requires
/// only INSERT and UPDATE triggers because it must not install a self-referential
/// DELETE trigger. Returns `(columns_added, triggers_created)`.
pub fn ensure_crdt_columns_and_triggers(
    tx: &Transaction,
    table_name: &str,
) -> Result<(bool, bool), CrdtSetupError> {
    let columns_added = ensure_crdt_columns(tx, table_name)?;

    let triggers_created = if !has_all_triggers(tx, table_name)? {
        matches!(
            setup_triggers_for_table(tx, table_name, false)?,
            TriggerSetupResult::Success
        )
    } else {
        false
    };

    Ok((columns_added, triggers_created))
}

/// Whether `table_name` carries every CRDT trigger it needs: insert and
/// update, plus delete for every table but the delete log itself. A table
/// missing any one of them does not track that kind of write.
pub(crate) fn has_all_triggers(conn: &Connection, table_name: &str) -> rusqlite::Result<bool> {
    let trigger_names: &[&str] = if table_name == DELETED_ROWS_TABLE {
        &[INSERT_TRIGGER_TPL, UPDATE_TRIGGER_TPL]
    } else {
        &[INSERT_TRIGGER_TPL, UPDATE_TRIGGER_TPL, DELETE_TRIGGER_TPL]
    };
    for template in trigger_names {
        let trigger_name = template.replace("{TABLE_NAME}", table_name);
        let exists: bool = conn.query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'trigger' AND name = ?",
            [&trigger_name],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(false);
        }
    }
    Ok(true)
}

mod sql;

use sql::{
    drop_trigger_sql, generate_delete_trigger_sql, generate_insert_trigger_sql,
    generate_update_trigger_sql,
};

#[cfg(test)]
mod tests;
