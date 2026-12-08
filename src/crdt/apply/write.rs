//! The two SQL writers the apply loop ends in, wrapped in a savepoint so a
//! constraint failure of an INSERT or UPDATE can be recovered per row,
//! plus the signature-map helpers `SignatureApplyPolicy` uses to reproduce
//! today's flat `[column]` replace-or-remove shape.
//!
//! Split out of `engine.rs` to keep both files inside the repo's file-size
//! cap. Note the column ordering in [`write_insert`]: the staged remote
//! columns precede the crate's own, and SQLite takes the first value for a
//! column named twice — which is why the row loop must filter the crate's
//! own column names out of remote input before staging them.

use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;

use crate::crdt::apply::policy_types::SignatureWrite;
use crate::crdt::apply::report::ConstraintKind;
use crate::crdt::apply::row::StagedColumn;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::trigger::ColumnInfo;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;

/// A row's INSERT/UPDATE either landed, or failed with a raw `rusqlite`
/// error the caller must classify (only a constraint violation is
/// recoverable — see [`classify_constraint`]).
pub(super) enum WriteOutcome {
    Written,
    SqlFailure(rusqlite::Error),
}

const ROW_SAVEPOINT: &str = "haex_apply_row";

/// Wrap `write_fn` in a SQLite savepoint: on success, release it; on
/// failure, return the raw error for the caller to classify (constraint
/// failures are handled by the caller rolling back the savepoint itself,
/// since only a classified constraint violation is recoverable).
pub(super) fn in_row_savepoint(
    tx: &Transaction<'_>,
    write_fn: impl FnOnce() -> rusqlite::Result<usize>,
) -> Result<WriteOutcome, DatabaseError> {
    tx.execute_batch(&format!("SAVEPOINT {ROW_SAVEPOINT}"))?;
    match write_fn() {
        Ok(1) => {
            tx.execute_batch(&format!("RELEASE SAVEPOINT {ROW_SAVEPOINT}"))?;
            Ok(WriteOutcome::Written)
        }
        // Conflict IGNORE clauses and RAISE(IGNORE) triggers may succeed
        // without writing anything. Never report winners or run after_row
        // unless exactly the intended row was written.
        Ok(changed) => Ok(WriteOutcome::SqlFailure(
            rusqlite::Error::StatementChangedRows(changed),
        )),
        Err(source) => Ok(WriteOutcome::SqlFailure(source)),
    }
}

/// Roll back and release the row savepoint after a classified constraint
/// failure, before the write is retried or reported to `on_constraint`.
pub(super) fn rollback_row_savepoint(tx: &Transaction<'_>) -> Result<(), DatabaseError> {
    tx.execute_batch(&format!(
        "ROLLBACK TO SAVEPOINT {ROW_SAVEPOINT}; RELEASE SAVEPOINT {ROW_SAVEPOINT}"
    ))?;
    Ok(())
}

/// Classify a SQL error from a row's INSERT or UPDATE as a recoverable NOT
/// NULL, UNIQUE, PRIMARY KEY or CHECK constraint violation, or `None` for
/// anything else (which always aborts the batch regardless of any policy
/// hook).
///
/// SQLite renders a PRIMARY KEY conflict with the same message text as a
/// UNIQUE conflict ("UNIQUE constraint failed: ..."); only the extended
/// error code (1555 vs 2067) tells them apart, which is why this matches on
/// `ffi_err.extended_code` rather than the message string.
pub(super) fn classify_constraint(err: &rusqlite::Error) -> Option<ConstraintKind> {
    let rusqlite::Error::SqliteFailure(ffi_err, _) = err else {
        return None;
    };
    match ffi_err.extended_code {
        rusqlite::ffi::SQLITE_CONSTRAINT_NOTNULL => Some(ConstraintKind::NotNull),
        rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE => Some(ConstraintKind::Unique),
        rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => Some(ConstraintKind::PrimaryKey),
        rusqlite::ffi::SQLITE_CONSTRAINT_CHECK => Some(ConstraintKind::Check),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_update(
    tx: &Transaction<'_>,
    table_name: &str,
    staged: &[StagedColumn<'_>],
    unique_clear_columns: &[String],
    column_hlcs_json: &str,
    max_hlc_for_row: &str,
    where_clause: &str,
    pk_values: &[serde_json::Value],
    has_sigs_column: bool,
) -> Result<WriteOutcome, DatabaseError> {
    // Keep permits policy-owned metadata with an opaque encoding. Avoid
    // reading or rewriting that column unless a winner requests Replace.
    let write_sigs = has_sigs_column
        && staged
            .iter()
            .any(|s| matches!(s.signature, SignatureWrite::Replace(_)));
    let mut set_parts: Vec<String> = staged
        .iter()
        .map(|s| format!("\"{}\" = ?", s.change.column_name))
        .collect();
    set_parts.extend(
        unique_clear_columns
            .iter()
            .map(|column| format!("\"{column}\" = NULL")),
    );
    set_parts.push(format!("{COLUMN_HLCS_COLUMN} = ?"));
    set_parts.push(format!("{HLC_TIMESTAMP_COLUMN} = ?"));
    if write_sigs {
        set_parts.push(format!("{COLUMN_SIGS_COLUMN} = ?"));
    }
    let sql = format!(
        "UPDATE \"{table_name}\" SET {} WHERE {where_clause}",
        set_parts.join(", ")
    );

    let mut params: Vec<SqlValue> = Vec::with_capacity(staged.len() + 3 + pk_values.len());
    for s in staged {
        params.push(s.value.clone());
    }
    params.push(SqlValue::Text(column_hlcs_json.to_string()));
    params.push(SqlValue::Text(max_hlc_for_row.to_string()));
    if write_sigs {
        params.push(SqlValue::Text(merge_sigs_json(
            tx,
            table_name,
            where_clause,
            pk_values,
            staged,
        )?));
    }
    for v in ValueConverter::convert_params(pk_values)? {
        params.push(v);
    }

    let param_refs: Vec<&dyn rusqlite::ToSql> =
        params.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    match in_row_savepoint(tx, || tx.execute(&sql, &*param_refs))? {
        WriteOutcome::Written => Ok(WriteOutcome::Written),
        WriteOutcome::SqlFailure(source)
            if source.sqlite_error_code() == Some(rusqlite::ErrorCode::TooBig) =>
        {
            Err(DatabaseError::ValueTooLarge { sql })
        }
        WriteOutcome::SqlFailure(source) => Ok(WriteOutcome::SqlFailure(source)),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_insert(
    tx: &Transaction<'_>,
    table_name: &str,
    schema: &[ColumnInfo],
    row_pks: &serde_json::Map<String, serde_json::Value>,
    staged: &[StagedColumn<'_>],
    column_hlcs_json: &str,
    max_hlc_for_row: &str,
    has_sigs_column: bool,
) -> Result<WriteOutcome, DatabaseError> {
    let mut columns: Vec<String> = Vec::new();
    let mut values: Vec<SqlValue> = Vec::new();

    let pk_columns: Vec<&ColumnInfo> = schema.iter().filter(|c| c.is_pk).collect();
    let pk_json_values: Vec<serde_json::Value> = pk_columns
        .iter()
        .map(|c| row_pks[&c.name].clone())
        .collect();
    for (c, v) in pk_columns
        .iter()
        .zip(ValueConverter::convert_params(&pk_json_values)?)
    {
        columns.push(c.name.clone());
        values.push(v);
    }
    for s in staged {
        columns.push(s.change.column_name.clone());
        values.push(s.value.clone());
    }
    columns.push(COLUMN_HLCS_COLUMN.to_string());
    columns.push(HLC_TIMESTAMP_COLUMN.to_string());
    values.push(SqlValue::Text(column_hlcs_json.to_string()));
    values.push(SqlValue::Text(max_hlc_for_row.to_string()));
    if has_sigs_column {
        let sigs_json = build_sigs_json_for_insert(staged);
        columns.push(COLUMN_SIGS_COLUMN.to_string());
        values.push(SqlValue::Text(sigs_json));
    }

    let placeholders = vec!["?"; columns.len()].join(", ");
    let quoted: Vec<String> = columns.iter().map(|c| format!("\"{c}\"")).collect();
    let sql = format!(
        "INSERT INTO \"{table_name}\" ({}) VALUES ({placeholders})",
        quoted.join(", ")
    );
    let param_refs: Vec<&dyn rusqlite::ToSql> =
        values.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    match in_row_savepoint(tx, || tx.execute(&sql, &*param_refs))? {
        WriteOutcome::Written => Ok(WriteOutcome::Written),
        WriteOutcome::SqlFailure(source)
            if source.sqlite_error_code() == Some(rusqlite::ErrorCode::TooBig) =>
        {
            Err(DatabaseError::ValueTooLarge { sql })
        }
        WriteOutcome::SqlFailure(source) => Ok(WriteOutcome::SqlFailure(source)),
    }
}

/// Serialise the column-signature JSON map for a fresh INSERT — only staged
/// columns whose [`SignatureWrite`] is `Replace(Some(_))` land in the map;
/// `Keep` and `Replace(None)` both contribute nothing, since a fresh row has
/// no prior entry to keep.
fn build_sigs_json_for_insert(staged: &[StagedColumn<'_>]) -> String {
    let mut map = serde_json::Map::new();
    for s in staged {
        if let SignatureWrite::Replace(Some(sig)) = &s.signature {
            map.insert(s.change.column_name.clone(), sig.clone());
        }
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string())
}

/// Merge staged sigs into the row's existing column-signature JSON for an
/// UPDATE, per column: `Replace(Some(_))` inserts, `Replace(None)` removes,
/// `Keep` leaves that column's existing entry untouched.
fn merge_sigs_json(
    tx: &Transaction<'_>,
    table_name: &str,
    where_clause: &str,
    pk_values: &[serde_json::Value],
    staged: &[StagedColumn<'_>],
) -> Result<String, DatabaseError> {
    let sql = format!("SELECT {COLUMN_SIGS_COLUMN} FROM \"{table_name}\" WHERE {where_clause}");
    let sql_params = ValueConverter::convert_params(pk_values)?;
    let param_refs: Vec<&dyn rusqlite::ToSql> = sql_params
        .iter()
        .map(|v| v as &dyn rusqlite::ToSql)
        .collect();
    let mut stmt = tx.prepare(&sql)?;
    // The row exists (the caller only merges for an UPDATE); a NULL map is
    // empty, but a read error or corrupt map must not wipe the other
    // columns' signatures.
    let existing: Option<String> = stmt.query_row(&*param_refs, |r| r.get(0))?;
    let mut map: serde_json::Map<String, serde_json::Value> = match existing.as_deref() {
        None => serde_json::Map::new(),
        Some(raw) => {
            serde_json::from_str(raw).map_err(|source| DatabaseError::SerializationError {
                context: format!("{COLUMN_SIGS_COLUMN} of a row in '{table_name}'"),
                source,
            })?
        }
    };
    for s in staged {
        match &s.signature {
            SignatureWrite::Replace(Some(sig)) => {
                map.insert(s.change.column_name.clone(), sig.clone());
            }
            SignatureWrite::Replace(None) => {
                map.remove(&s.change.column_name);
            }
            SignatureWrite::Keep => {}
        }
    }
    Ok(serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string()))
}
