//! The migrations [`super::Database::open`] and
//! [`super::Database::apply_migrations`] run. Each gives the columns it added
//! their baseline; the latter also signs what it stamped before it commits
//! (spec 003). Part of [`super`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, Transaction};

use super::{schema, sign_upgrade, DatabaseInner};
use crate::crdt::resend;
use crate::crdt::sign::commit::sign_pending;
use crate::crdt::trigger::{
    check_renamed_table, has_misplaced_triggers, has_no_crdt_triggers, setup_triggers_for_table,
};
use crate::database::schema::{settle_schema_change, ColumnChange, SyncedColumns};
use crate::db::error::DatabaseError;
use crate::db::migrations::{run_migrations_with, MigrationHooks, MigrationReport};
use crate::error::Result;
use crate::migration::MigrationSource;

/// The migrations of an open. Its triggers sign as they fire, and the open
/// signs new and renamed tables afterwards.
pub(super) fn run_on_open(
    conn: &mut Connection,
    source: &dyn MigrationSource,
) -> Result<MigrationReport> {
    let previous_schema = RefCell::new(schema::synced_table_columns(conn)?);
    run_migrations_with(
        conn,
        source,
        &MigrationHooks {
            changed: &|_| {},
            before_commit: &|tx, changes| {
                let current_schema = schema::synced_table_columns(tx)?;
                let previous = previous_schema.borrow().clone();
                settle_schema_change(tx, &previous, &current_schema, changes)?;
                baseline_new_columns(tx, &previous, &current_schema, changes)?;
                *previous_schema.borrow_mut() = current_schema;
                Ok(())
            },
        },
    )
}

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
            changed: &|change| match change {
                ColumnChange::Renamed(rename) => {
                    inner
                        .context
                        .rename_pending_column(&rename.table, &rename.old, &rename.new);
                }
                ColumnChange::Added { table, column } | ColumnChange::Dropped { table, column } => {
                    inner.context.drop_pending_column(table, column);
                }
                ColumnChange::TableRenamed { .. } => {}
            },
            before_commit: &|tx, changes| {
                let current_schema = schema::synced_table_columns(tx)?;
                let previous = previous_schema.borrow().clone();
                settle_schema_change(tx, &previous, &current_schema, changes)?;
                resend::assign_deliveries(tx, &inner.hlc)?;
                sign_schema_changes(inner, tx, &previous, &current_schema, changes)?;
                inner.context.remove_pending_for_missing_tables(tx)?;
                sign_pending(tx, &inner.context, inner.signature_provider.as_ref()).map(|_| {
                    *previous_schema.borrow_mut() = current_schema;
                })
            },
        },
    )
}

/// Baselines the columns the migration added and signs again every table it
/// renamed or created.
fn sign_schema_changes(
    inner: &DatabaseInner,
    tx: &Transaction<'_>,
    previous: &SyncedColumns,
    current: &SyncedColumns,
    changes: &[ColumnChange],
) -> Result<()> {
    let provider = inner.signature_provider.as_ref();
    let renamed_tables = baseline_new_columns(tx, previous, current, changes)?;
    for table in current.keys() {
        if !previous.contains_key(table) || renamed_tables.contains(table.as_str()) {
            sign_upgrade::resign_table_identity(tx, table, &inner.hlc, provider)?;
        }
    }
    Ok(())
}

/// Gives the columns the migration added to a synced table their baseline and
/// sets that table's triggers up again, so later migrations stamp them. A
/// column it renamed is not added: its records moved with it (spec 007); a
/// column added under a name a rename or a drop freed is. Returns the tables
/// that carry the triggers of another name, which are left as they are. A
/// table the migration renamed is checked against the rules of synced tables.
fn baseline_new_columns<'a>(
    tx: &Transaction<'_>,
    previous: &SyncedColumns,
    current: &'a SyncedColumns,
    changes: &[ColumnChange],
) -> Result<HashSet<&'a str>> {
    let (moved, freed) = moved_and_freed(changes);
    let earlier_names = earlier_names(changes);
    let mut renamed_tables = HashSet::new();
    for (table, columns) in current {
        if has_misplaced_triggers(tx, table).map_err(DatabaseError::from)? {
            renamed_tables.insert(table.as_str());
        }
        if earlier_names.contains_key(&table.to_ascii_lowercase()) {
            check_renamed_table(tx, table).map_err(DatabaseError::from)?;
        }
        // A table the migration created has no earlier columns of its own. One
        // rebuilt under the name of a synced table takes over that one's.
        let old_columns = earlier_names
            .get(&table.to_ascii_lowercase())
            .and_then(|earlier| previous.get(earlier))
            .or_else(|| previous.get(table));
        let Some(old_columns) = old_columns else {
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
        if added.is_empty() {
            continue;
        }
        schema::baseline_added_columns(tx, table, &added)?;
        if !renamed_tables.contains(table.as_str())
            && !has_no_crdt_triggers(tx, table).map_err(DatabaseError::from)?
        {
            setup_triggers_for_table(tx, table, true).map_err(DatabaseError::from)?;
        }
    }
    Ok(renamed_tables)
}

/// The name each renamed table had before the migration, by its lowercase
/// name at the end.
fn earlier_names(changes: &[ColumnChange]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for change in changes {
        if let ColumnChange::TableRenamed { from, to } = change {
            let earlier = names
                .remove(&from.to_ascii_lowercase())
                .unwrap_or_else(|| from.clone());
            names.insert(to.to_ascii_lowercase(), earlier);
        }
    }
    names
}

type ColumnKeys = HashSet<(String, String)>;

/// The columns that hold a renamed column's records at the migration's end,
/// and the names a rename or a drop took from their column on the way.
fn moved_and_freed(changes: &[ColumnChange]) -> (ColumnKeys, ColumnKeys) {
    let (mut moved, mut freed) = (HashSet::new(), HashSet::new());
    for change in changes {
        match change {
            ColumnChange::Renamed(rename) => {
                moved.remove(&key(&rename.table, &rename.old));
                moved.insert(key(&rename.table, &rename.new));
                freed.insert(key(&rename.table, &rename.old));
            }
            ColumnChange::Added { table, column } | ColumnChange::Dropped { table, column } => {
                moved.remove(&key(table, column));
                freed.insert(key(table, column));
            }
            ColumnChange::TableRenamed { from, to } => {
                rename_table(&mut moved, from, to);
                rename_table(&mut freed, from, to);
            }
        }
    }
    (moved, freed)
}

fn rename_table(keys: &mut ColumnKeys, from: &str, to: &str) {
    *keys = std::mem::take(keys)
        .into_iter()
        .map(|(table, column)| match table.eq_ignore_ascii_case(from) {
            true => key(to, &column),
            false => (table, column),
        })
        .collect();
}

fn key(table: &str, column: &str) -> (String, String) {
    (table.to_ascii_lowercase(), column.to_ascii_lowercase())
}
