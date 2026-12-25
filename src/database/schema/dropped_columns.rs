//! What a schema change dropped (spec 014). Part of [`super`].
//!
//! The synced columns before and after the change are compared, following the
//! renames between them. A table rebuild that leaves a column out has no
//! `DROP COLUMN` statement, so statements alone would not tell.

use std::collections::BTreeMap;

use rusqlite::Transaction;

use super::delete_log::{move_delete_log, queue_delete_log};
use super::renamed_columns::ColumnRename;
use super::{
    drop_column_records, synced_table_columns, ColumnChange, SchemaChange, NO_SYNC_SUFFIX,
};
use crate::crdt::dropped::{self, DroppedColumns};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold;
use crate::crdt::resend;
use crate::error::Result;

/// The shipped columns of every synced table, by table.
pub(crate) type SyncedColumns = BTreeMap<String, Vec<String>>;

/// The schema changes of one write transaction.
#[derive(Default)]
pub(crate) struct SchemaLog {
    before: Option<SyncedColumns>,
    changes: Vec<ColumnChange>,
}

impl SchemaLog {
    /// Reads the schema before the transaction's first schema statement.
    pub fn begin(&mut self, tx: &Transaction<'_>) -> Result<()> {
        if self.before.is_none() {
            self.before = Some(synced_table_columns(tx)?);
        }
        Ok(())
    }

    /// Whether the transaction ran a schema statement.
    pub fn has_begun(&self) -> bool {
        self.before.is_some()
    }

    /// Notes the renames and drops of a statement that ran.
    pub fn note(&mut self, change: &SchemaChange) {
        let SchemaChange::Altered {
            table,
            renamed_to,
            renamed_columns,
            dropped_columns,
            ..
        } = change
        else {
            return;
        };
        self.changes
            .extend(renamed_columns.iter().map(|(old, new)| {
                ColumnChange::Renamed(ColumnRename {
                    table: table.clone(),
                    old: old.clone(),
                    new: new.clone(),
                })
            }));
        self.changes
            .extend(dropped_columns.iter().map(|column| ColumnChange::Dropped {
                table: table.clone(),
                column: column.clone(),
            }));
        self.changes
            .extend(renamed_to.iter().map(|to| ColumnChange::TableRenamed {
                from: table.clone(),
                to: to.clone(),
            }));
    }

    /// Settles the transaction's schema changes before it signs and commits.
    pub fn finish(&self, tx: &Transaction<'_>, hlc: &HlcService) -> Result<()> {
        let Some(before) = &self.before else {
            return Ok(());
        };
        settle_schema_change(tx, before, &synced_table_columns(tx)?, &self.changes)?;
        resend::assign_deliveries(tx, hlc)?;
        Ok(())
    }
}

/// Brings the list of dropped columns and what hangs on it in step with a
/// schema change from `previous` to `current` that made `changes`:
///
/// - A column that left sync is listed. Its clocks, signatures, queued
///   resends and held values go; the rest of a held group stays.
/// - Entries follow a table rename, and end when the column exists again or
///   the table is gone.
/// - The delete log of a table rebuilt by renaming the old one away comes
///   back to its name, and that of a renamed one is queued for resend.
pub(crate) fn settle_schema_change(
    tx: &Transaction<'_>,
    previous: &SyncedColumns,
    current: &SyncedColumns,
    changes: &[ColumnChange],
) -> Result<()> {
    let Some(listed) = dropped::read(tx)? else {
        return Ok(());
    };
    let mut list = DroppedColumns::new();
    for (table, column) in &listed {
        list.extend(
            table_now(table, current, changes).map(|now| (now.to_string(), column.clone())),
        );
    }
    for (table, columns) in previous {
        let Some(now) = table_now(table, current, changes) else {
            continue;
        };
        let renamed_away = final_name(table, changes);
        if !renamed_away.eq_ignore_ascii_case(now) {
            move_delete_log(tx, renamed_away, now)?;
        }
        if now != table {
            queue_delete_log(tx, now)?;
        }
        let left = &current[now];
        let gone: Vec<String> = columns
            .iter()
            .filter(|c| !c.ends_with(NO_SYNC_SUFFIX) && !left.contains(c))
            .filter(|c| left_sync(c, [renamed_away, now], left, changes))
            .cloned()
            .collect();
        if gone.is_empty() {
            continue;
        }
        drop_column_records(tx, now, &gone)?;
        // Peers may name the table either way; the old name can meanwhile
        // belong to another table.
        let reused = |column: &String| current.get(table).is_some_and(|c| c.contains(column));
        let held: Vec<(&str, &str)> = gone
            .iter()
            .flat_map(|column| {
                let old = (!reused(column)).then_some((table.as_str(), column.as_str()));
                old.into_iter().chain([(now, column.as_str())])
            })
            .collect();
        hold::store::drop_columns(tx, &held)?;
        list.extend(gone.into_iter().map(|column| (now.to_string(), column)));
    }
    list.retain(|(table, column)| !current[table].contains(column));
    if list != listed {
        dropped::replace(tx, &list)?;
    }
    Ok(())
}

/// The name `table` has after the renames of `changes`.
fn final_name<'a>(table: &'a str, changes: &'a [ColumnChange]) -> &'a str {
    changes.iter().fold(table, |name, change| match change {
        ColumnChange::TableRenamed { from, to } if from.eq_ignore_ascii_case(name) => to,
        _ => name,
    })
}

/// The synced table that continues `table`: the one it was renamed to, or
/// one rebuilt under its name.
fn table_now<'a>(
    table: &str,
    current: &'a SyncedColumns,
    changes: &[ColumnChange],
) -> Option<&'a str> {
    [final_name(table, changes), table]
        .into_iter()
        .find_map(|name| current.get_key_value(name))
        .map(|(name, _)| name.as_str())
}

/// Whether the values of `column`, which its table no longer has, are gone. A
/// renamed column still has them, unless its new name keeps it out of sync.
/// `tables` are the names the table ends under, before and after a rebuild.
fn left_sync(column: &str, tables: [&str; 2], left: &[String], changes: &[ColumnChange]) -> bool {
    let mut name = column;
    for (at, change) in changes.iter().enumerate() {
        let is_table = |other: &str| {
            let name = final_name(other, &changes[at + 1..]);
            tables.iter().any(|table| name.eq_ignore_ascii_case(table))
        };
        match change {
            ColumnChange::Renamed(rename)
                if rename.old.eq_ignore_ascii_case(name) && is_table(&rename.table) =>
            {
                name = &rename.new;
            }
            ColumnChange::Dropped { table, column }
                if column.eq_ignore_ascii_case(name) && is_table(table) =>
            {
                return true;
            }
            _ => {}
        }
    }
    name.ends_with(NO_SYNC_SUFFIX) || !left.iter().any(|c| c.eq_ignore_ascii_case(name))
}
