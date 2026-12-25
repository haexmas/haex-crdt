//! The clock of a column added to rows that already exist. Part of
//! [`super`].

use rusqlite::Transaction;

use super::NO_SYNC_SUFFIX;
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN, SIGN_FUNCTION_NAME,
};
use crate::crdt::scanner::partition_columns;
use crate::crdt::trigger::{get_table_schema, row_hlcs_json};
use crate::db::error::DatabaseError;
use crate::error::Result;

/// HLC of a column that was added to a table that already holds rows. It is
/// older than any real write, so a value another device wrote to the column
/// wins over the default every existing row received, while the default
/// still ships and fills the column on a device that never wrote it.
const NEW_COLUMN_BASELINE_HLC: &str = "0/1";

/// Gives every existing row of `table` the baseline HLC for the columns an
/// `ALTER TABLE ... ADD COLUMN` added, and signs the default under it (in a
/// transaction the crate opened, before it commits). Without an entry the
/// scanner falls back to the row HLC, which would stamp the default with a
/// time newer than a peer's real edit of that column.
pub(crate) fn baseline_added_columns(
    tx: &Transaction,
    table: &str,
    added: &[String],
) -> Result<()> {
    let schema = get_table_schema(tx, table).map_err(DatabaseError::from)?;
    let (pks, synced_columns) = partition_columns(&schema);
    let pk_args: String = pks
        .iter()
        .map(|pk| format!(", '{}', \"{}\"", pk.name.replace('\'', "''"), pk.name))
        .collect();
    let others: Vec<String> = synced_columns
        .into_iter()
        .map(|column| column.name.clone())
        .filter(|name| !added.contains(name))
        .collect();
    if !others.is_empty() {
        // A row without column HLCs ships every column under its row HLC;
        // the baseline's entry would hide the others.
        let row_hlcs = row_hlcs_json(&others, HLC_TIMESTAMP_COLUMN);
        tx.execute_batch(&format!(
            "UPDATE \"{table}\" SET {COLUMN_HLCS_COLUMN} = {row_hlcs} \
             WHERE COALESCE({COLUMN_HLCS_COLUMN}, '{{}}') = '{{}}' \
             AND {HLC_TIMESTAMP_COLUMN} IS NOT NULL"
        ))
        .map_err(DatabaseError::from)?;
    }
    for column in added {
        if column.ends_with(NO_SYNC_SUFFIX) {
            continue;
        }
        tx.execute(
            &format!(
                "UPDATE \"{table}\" SET {COLUMN_HLCS_COLUMN} = \
                 json_set(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'), '$.\"' || ?1 || '\"', ?2), \
                 {COLUMN_SIGS_COLUMN} = json_patch(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}'), \
                 json_object(?1, {SIGN_FUNCTION_NAME}(?3, ?1, ?2, \"{column}\"{pk_args}))) \
                 WHERE json_extract({COLUMN_HLCS_COLUMN}, '$.\"' || ?1 || '\"') IS NULL"
            ),
            [column.as_str(), NEW_COLUMN_BASELINE_HLC, table],
        )
        .map_err(DatabaseError::from)?;
    }
    Ok(())
}
