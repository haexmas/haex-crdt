//! The migrations [`super::Database::apply_migrations`] runs, each signed
//! before it commits (spec 003). Part of [`super`].

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};

use rusqlite::{Connection, Transaction};

use super::{schema, sign_upgrade, DatabaseInner};
use crate::crdt::sign::commit::sign_pending;
use crate::database::schema::ColumnRename;
use crate::db::error::DatabaseError;
use crate::db::migrations::{run_migrations_with, MigrationHooks, MigrationReport};
use crate::error::Result;

/// Runs the pending migrations. Rows a migration writes are signed before
/// that migration commits: in one provider call while signing is deferred,
/// which ends with the first commit, and in their triggers after that.
pub(super) fn run_signed(inner: &DatabaseInner, conn: &mut Connection) -> Result<MigrationReport> {
    let _signing = inner.context.defer_signing();
    let previous_schema = RefCell::new(schema::synced_table_columns(conn)?);
    run_migrations_with(
        conn,
        inner.migration_source.as_ref(),
        &MigrationHooks {
            renamed: &|rename| {
                inner
                    .context
                    .rename_pending_column(&rename.table, &rename.old, &rename.new);
            },
            before_commit: &|tx, renamed| {
                let current_schema = schema::synced_table_columns(tx)?;
                let previous = previous_schema.borrow().clone();
                sign_schema_changes(inner, tx, &previous, &current_schema, renamed)?;
                inner.context.remove_pending_for_missing_tables(tx)?;
                sign_pending(tx, &inner.context, inner.signature_provider.as_ref()).map(|_| {
                    *previous_schema.borrow_mut() = current_schema;
                })
            },
        },
    )
}

/// Baselines the columns the migration added and signs again every table it
/// renamed or created. A column it renamed is not added: its records moved
/// with it (spec 007); a column added under a name a rename freed is.
fn sign_schema_changes(
    inner: &DatabaseInner,
    tx: &Transaction<'_>,
    previous: &BTreeMap<String, Vec<String>>,
    current: &BTreeMap<String, Vec<String>>,
    renamed: &[ColumnRename],
) -> Result<()> {
    let provider = inner.signature_provider.as_ref();
    let moved = renamed_destinations(renamed);
    // A name a rename freed and a later statement took again is a new column.
    let freed: HashSet<(String, String)> = renamed
        .iter()
        .map(|rename| key(&rename.table, &rename.old))
        .filter(|freed| !moved.contains(freed))
        .collect();
    let mut renamed_tables = HashSet::new();
    for table in current.keys() {
        if crate::crdt::trigger::has_misplaced_triggers(tx, table).map_err(DatabaseError::from)? {
            renamed_tables.insert(table.as_str());
        }
    }
    for (table, columns) in current {
        let Some(old_columns) = previous.get(table) else {
            sign_upgrade::resign_table_identity(tx, table, &inner.hlc, provider)?;
            continue;
        };
        let added: Vec<String> = columns
            .iter()
            .filter(|column| {
                let column_key = key(table, column);
                (!old_columns.contains(column) || freed.contains(&column_key))
                    && !moved.contains(&column_key)
            })
            .cloned()
            .collect();
        if !added.is_empty() {
            schema::baseline_added_columns(tx, table, &added)?;
        }
        if renamed_tables.contains(table.as_str()) {
            sign_upgrade::resign_table_identity(tx, table, &inner.hlc, provider)?;
        }
    }
    Ok(())
}

/// The columns that hold a renamed column's records at the migration's end:
/// each rename's new name, unless a later rename moved it on.
fn renamed_destinations(renamed: &[ColumnRename]) -> HashSet<(String, String)> {
    let mut moved = HashSet::new();
    for rename in renamed {
        moved.remove(&key(&rename.table, &rename.old));
        moved.insert(key(&rename.table, &rename.new));
    }
    moved
}

fn key(table: &str, column: &str) -> (String, String) {
    (table.to_ascii_lowercase(), column.to_ascii_lowercase())
}
