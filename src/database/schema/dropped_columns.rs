//! What a schema change dropped (spec 014). Part of [`super`].
//!
//! The synced columns before and after the change are compared, following the
//! renames between them. A table rebuild that leaves a column out has no
//! `DROP COLUMN` statement, so statements alone would not tell.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Transaction;

use super::delete_log::{move_delete_log, queue_delete_log, remove_delete_log};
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

    /// Runs after a statement and before the records follow its `change`.
    pub fn before_records(&self, tx: &Transaction<'_>, change: &SchemaChange) -> Result<()> {
        match (&self.before, change) {
            (
                Some(before),
                SchemaChange::Altered {
                    table,
                    renamed_to: Some(to),
                    ..
                },
            ) => retire_deletes(tx, before, &self.changes, table, to),
            _ => Ok(()),
        }
    }

    /// Notes the renames and drops of a statement that ran.
    pub fn note(&mut self, change: &SchemaChange) {
        let SchemaChange::Altered {
            table,
            renamed_to,
            added_columns,
            renamed_columns,
            dropped_columns,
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
            .extend(added_columns.iter().map(|column| ColumnChange::Added {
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
///   resends and held values go; the rest of a held group stays. The held
///   values also go when the change dropped the column and added a new one of
///   that name.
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
    let takers = takers(previous, changes);
    let mut list = DroppedColumns::new();
    for (table, column) in &listed {
        list.extend(
            table_now(table, &takers, current, changes)
                .map(|now| (now.to_string(), column.clone())),
        );
    }
    for (table, columns) in previous {
        let Some(now) = table_now(table, &takers, current, changes) else {
            continue;
        };
        let renamed_away = final_name(table, changes);
        for name in names_after(table, changes) {
            if !current.contains_key(name) {
                move_delete_log(tx, name, now)?;
            }
        }
        if now != table {
            queue_delete_log(tx, now)?;
        }
        let left = &current[now];
        let tables = [renamed_away, now];
        let mut gone: Vec<String> = columns
            .iter()
            .filter(|c| !c.ends_with(NO_SYNC_SUFFIX))
            .filter(|c| left_sync(c, table, tables, left, changes))
            .cloned()
            .collect();
        for column in passing_columns(tables, changes) {
            if !contains_name(columns, column) && !contains_name(left, column) {
                gone.push(column.to_string());
            }
        }
        if gone.is_empty() {
            continue;
        }
        // A new column of the name has records of its own already, whatever
        // its letter case: SQLite takes both for one column.
        let absent: Vec<String> = gone
            .iter()
            .filter(|c| !contains_name(left, c))
            .cloned()
            .collect();
        drop_column_records(tx, now, &absent)?;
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

fn contains_name(columns: &[String], name: &str) -> bool {
    columns.iter().any(|c| c.eq_ignore_ascii_case(name))
}

/// The shipped columns `changes` dropped from the table that ends under one
/// of `tables`, including one they added first: a peer that ran the same
/// changes apart can have sent values for it.
fn passing_columns<'a>(
    tables: [&'a str; 2],
    changes: &'a [ColumnChange],
) -> impl Iterator<Item = &'a str> {
    let mut seen = BTreeSet::new();
    changes
        .iter()
        .enumerate()
        .filter_map(move |(at, change)| match change {
            ColumnChange::Dropped { table, column }
                if !column.ends_with(NO_SYNC_SUFFIX)
                    && ends_as(table, &tables, &changes[at + 1..]) =>
            {
                Some(column.as_str())
            }
            _ => None,
        })
        .filter(move |column| seen.insert(*column))
}

/// Whether `table` has one of the names `tables` after `changes`.
fn ends_as(table: &str, tables: &[&str], changes: &[ColumnChange]) -> bool {
    let name = final_name(table, changes);
    tables.iter().any(|table| name.eq_ignore_ascii_case(table))
}

/// The name `table` has after the renames of `changes`.
fn final_name<'a>(table: &'a str, changes: &'a [ColumnChange]) -> &'a str {
    changes.iter().fold(table, |name, change| match change {
        ColumnChange::TableRenamed { from, to } if from.eq_ignore_ascii_case(name) => to,
        _ => name,
    })
}

/// The names under which `table` can continue after `changes`: its own final
/// name, then that of each table created under a name it had until a rename
/// took it away.
fn names_after<'a>(table: &'a str, changes: &'a [ColumnChange]) -> Vec<&'a str> {
    let mut names = vec![final_name(table, changes)];
    let mut had = vec![table];
    for (at, change) in changes.iter().enumerate() {
        let ColumnChange::TableRenamed { from, to } = change else {
            continue;
        };
        if had.iter().any(|name| name.eq_ignore_ascii_case(from)) {
            names.push(final_name(from, &changes[at + 1..]));
            had.push(to);
        }
    }
    names
}

/// The table of `previous` a rename in `changes` gave each name, by the
/// lowercase name, or the one that had it all along. A name only tables the
/// change created had is missing.
fn takers<'a>(previous: &'a SyncedColumns, changes: &[ColumnChange]) -> BTreeMap<String, &'a str> {
    let mut at: BTreeMap<String, &str> = previous
        .keys()
        .map(|table| (table.to_ascii_lowercase(), table.as_str()))
        .collect();
    for change in changes {
        if let ColumnChange::TableRenamed { from, to } = change {
            // A table the change created rebuilds the one of the name.
            if let Some(table) = at.remove(&from.to_ascii_lowercase()) {
                at.insert(to.to_ascii_lowercase(), table);
            }
        }
    }
    at
}

/// Asked before a table rename moves its recorded deletes, after `changes`:
/// if a table of `previous` takes the name of another one, that one was
/// dropped, and its deletes would hit the rows of the new table. They go.
pub(crate) fn retire_deletes(
    tx: &Transaction<'_>,
    previous: &SyncedColumns,
    changes: &[ColumnChange],
    from: &str,
    to: &str,
) -> Result<()> {
    let takers = takers(previous, changes);
    let Some(table) = takers.get(&from.to_ascii_lowercase()) else {
        return Ok(());
    };
    // The deletes under the name are those of the last table that had it.
    let last = takers.get(&to.to_ascii_lowercase()).copied().unwrap_or(to);
    if table.eq_ignore_ascii_case(last) {
        return Ok(());
    }
    remove_delete_log(tx, to)
}

/// The synced table that continues `table`: the one it was renamed to, or
/// one rebuilt under its name, whatever that is called now. Another table
/// that took the name over (`takers`) does not.
fn table_now<'a>(
    table: &str,
    takers: &BTreeMap<String, &str>,
    current: &'a SyncedColumns,
    changes: &[ColumnChange],
) -> Option<&'a str> {
    names_after(table, changes)
        .into_iter()
        .filter(|name| {
            let taker = takers.get(&name.to_ascii_lowercase());
            taker.is_none_or(|taker| taker.eq_ignore_ascii_case(table))
        })
        .find_map(|name| current.get_key_value(name))
        .map(|(name, _)| name.as_str())
}

/// Whether the values `column` of `table` had before `changes` are gone. A
/// renamed column still has them, unless its new name keeps it out of sync.
/// `tables` are the names the table ends under, before and after a rebuild.
///
/// A column added to the table itself took the name of one a rebuild left
/// out. One added to another table may be part of a rebuild that copies the
/// values over, so it says nothing.
fn left_sync(
    column: &str,
    table: &str,
    tables: [&str; 2],
    left: &[String],
    changes: &[ColumnChange],
) -> bool {
    let mut name = column;
    let mut table_name = table;
    for (at, change) in changes.iter().enumerate() {
        let is_table = |other: &str| ends_as(other, &tables, &changes[at + 1..]);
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
            ColumnChange::Added { table, column }
                if column.eq_ignore_ascii_case(name) && table.eq_ignore_ascii_case(table_name) =>
            {
                return true;
            }
            ColumnChange::TableRenamed { from, to } if from.eq_ignore_ascii_case(table_name) => {
                table_name = to;
            }
            _ => {}
        }
    }
    name.ends_with(NO_SYNC_SUFFIX) || !contains_name(left, name)
}
