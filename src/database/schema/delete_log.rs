//! The delete log of a renamed table (spec 014). Part of [`super`].

use rusqlite::Transaction;

use super::renamed_columns::without_triggers;
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
    SIGN_FUNCTION_NAME,
};
use crate::crdt::scanner::partition_columns;
use crate::crdt::trigger::{get_table_schema, row_hlcs_json};
use crate::db::error::DatabaseError;
use crate::error::Result;
use crate::table_names::TABLE_RESEND;

/// Moves the recorded deletes and queued resends of table `from` to `to`,
/// after a statement renamed it. Without this a delete no peer has pulled
/// yet names a table that no longer exists, and the row comes back.
///
/// The entry's `table_name` is signed again under its unchanged HLC. An entry
/// without an HLC was logged while the store opens; the stamp pass signs it.
pub(crate) fn move_delete_log(tx: &Transaction<'_>, from: &str, to: &str) -> Result<()> {
    let row_hlcs = row_hlcs_json(&shipped_columns(tx)?, HLC_TIMESTAMP_COLUMN);
    without_triggers(tx, || {
        tx.execute(
            &format!(
                "UPDATE {DELETED_ROWS_TABLE} SET table_name = ?2, \
                 {COLUMN_HLCS_COLUMN} = CASE \
                   WHEN {HLC_TIMESTAMP_COLUMN} IS NOT NULL \
                     AND COALESCE({COLUMN_HLCS_COLUMN}, '{{}}') = '{{}}' THEN {row_hlcs} \
                   ELSE {COLUMN_HLCS_COLUMN} END, \
                 {COLUMN_SIGS_COLUMN} = CASE \
                   WHEN {HLC_TIMESTAMP_COLUMN} IS NULL THEN {COLUMN_SIGS_COLUMN} \
                   ELSE json_patch(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}'), \
                     json_object('table_name', {SIGN_FUNCTION_NAME}( \
                       '{DELETED_ROWS_TABLE}', 'table_name', \
                       COALESCE(json_extract({COLUMN_HLCS_COLUMN}, '$.table_name'), \
                         {HLC_TIMESTAMP_COLUMN}), ?2, 'id', id))) END \
                 WHERE table_name = ?1 COLLATE NOCASE"
            ),
            [from, to],
        )
        .map_err(DatabaseError::from)?;
        tx.execute(
            &format!(
                "UPDATE OR REPLACE {TABLE_RESEND} SET table_name = ?2 \
                 WHERE table_name = ?1 COLLATE NOCASE"
            ),
            [from, to],
        )
        .map_err(DatabaseError::from)?;
        Ok(())
    })
}

/// Removes the recorded deletes and queued resends of a dropped `table`.
pub(super) fn remove_delete_log(tx: &Transaction<'_>, table: &str) -> Result<()> {
    for sql in [
        format!(
            "DELETE FROM {TABLE_RESEND} WHERE table_name = ?1 COLLATE NOCASE \
             OR (table_name = '{DELETED_ROWS_TABLE}' AND row_pks IN \
               (SELECT json_object('id', id) FROM {DELETED_ROWS_TABLE} \
                WHERE table_name = ?1 COLLATE NOCASE))"
        ),
        format!("DELETE FROM {DELETED_ROWS_TABLE} WHERE table_name = ?1 COLLATE NOCASE"),
    ] {
        tx.execute(&sql, [table]).map_err(DatabaseError::from)?;
    }
    Ok(())
}

/// Queues the recorded deletes of `table` for resend: a peer can be past
/// their HLC and still know them under the table's earlier name only.
pub(super) fn queue_delete_log(tx: &Transaction<'_>, table: &str) -> Result<()> {
    let names = shipped_columns(tx)?
        .iter()
        .map(|column| format!("('{column}')"))
        .collect::<Vec<_>>()
        .join(", ");
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_RESEND} (table_name, row_pks, column_name, delivered_at) \
             SELECT '{DELETED_ROWS_TABLE}', json_object('id', d.id), c.column1, '' \
             FROM {DELETED_ROWS_TABLE} d, (VALUES {names}) c \
             WHERE d.table_name = ?1 AND d.{HLC_TIMESTAMP_COLUMN} IS NOT NULL \
             ON CONFLICT (table_name, row_pks, column_name) DO UPDATE SET \
               delivered_at = excluded.delivered_at"
        ),
        [table],
    )
    .map_err(DatabaseError::from)?;
    Ok(())
}

/// The delete log's columns a scan ships.
fn shipped_columns(tx: &Transaction<'_>) -> Result<Vec<String>> {
    let schema = get_table_schema(tx, DELETED_ROWS_TABLE).map_err(DatabaseError::from)?;
    Ok(partition_columns(&schema)
        .1
        .iter()
        .map(|column| column.name.clone())
        .collect())
}
