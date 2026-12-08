//! The groups one apply call or retry works on, and which of them it holds
//! before writing anything (research R2, R3).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::apply::group_by_hlc_key;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::hlc::hlc_origin;
use crate::crdt::hlc_order;
use crate::crdt::hold::budget::Budget;
use crate::crdt::hold::store::{self, StoredGroup};
use crate::crdt::hold::{GroupView, HeldReason, Hold, HoldOptions};
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::{get_table_schema, ColumnInfo};
use crate::error::Result;

/// Which held groups a call retries besides its batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Retry {
    /// The held groups the batch can complete (R3).
    ForBatch,
    /// Every held group.
    All,
}

/// Reasons a held group keeps a write-time constraint for, which a change
/// to any other row can clear.
const CONSTRAINT_REASONS: [&str; 4] = ["unique", "primary_key", "check", "not_null"];

/// A transaction group one call works on.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub origin: Uuid,
    pub hlc: String,
    pub scope: Option<String>,
    /// The group's changes, each with its index: its position in the batch,
    /// or for a retried held group one past the batch and counting on.
    pub changes: Vec<(usize, ColumnChange)>,
    /// The stored group, when it was held before this call.
    pub stored: Option<(i64, HeldReason)>,
    /// Whether the group arrived in this call's batch.
    pub in_batch: bool,
}

impl Candidate {
    pub fn plain_changes(&self) -> Vec<ColumnChange> {
        self.changes.iter().map(|(_, c)| c.clone()).collect()
    }
}

/// A candidate the call holds, with why, and whether it is marked for a
/// fresh copy.
pub(crate) struct Held {
    pub candidate: Candidate,
    pub reason: HeldReason,
    pub refetch: bool,
}

/// The scope of a group: the lowest scope name among its tables, so the
/// answer does not depend on the order of its changes.
fn scope_of(changes: &[(usize, ColumnChange)], options: &HoldOptions<'_>) -> Option<String> {
    let tables: BTreeSet<&str> = changes.iter().map(|(_, c)| c.table_name.as_str()).collect();
    tables
        .into_iter()
        .filter_map(|table| options.policy.scope(table))
        .min()
}

/// The batch's groups, and the held groups `retry` names, merged: a batch
/// group held already is one candidate carrying both. In HLC order.
pub(crate) fn gather(
    conn: &Connection,
    batch: &[ColumnChange],
    retry: Retry,
    options: &HoldOptions<'_>,
) -> Result<Vec<Candidate>> {
    let indexed: Vec<(usize, ColumnChange)> = batch.iter().cloned().enumerate().collect();
    let mut candidates: BTreeMap<(Uuid, String), Candidate> = BTreeMap::new();
    for (hlc, changes) in group_by_hlc_key(indexed, |(_, c)| c.hlc_timestamp.as_str()) {
        let origin = hlc_origin(&hlc).unwrap_or_else(Uuid::nil);
        let stored = store::find(conn, origin, &hlc)?.map(|g| (g.id, g.reason));
        candidates.insert(
            (origin, hlc.clone()),
            Candidate {
                origin,
                scope: scope_of(&changes, options),
                hlc,
                changes,
                stored,
                in_batch: true,
            },
        );
    }

    let mut next_index = batch.len();
    for group in held_to_retry(conn, batch, retry)? {
        let key = (group.origin, group.hlc.clone());
        if candidates.contains_key(&key) {
            continue;
        }
        let changes: Vec<(usize, ColumnChange)> = group
            .changes
            .into_iter()
            .map(|c| {
                next_index += 1;
                (next_index - 1, c)
            })
            .collect();
        candidates.insert(
            key,
            Candidate {
                origin: group.origin,
                scope: group.scope,
                hlc: group.hlc,
                changes,
                stored: Some((group.id, group.reason)),
                in_batch: false,
            },
        );
    }

    let mut ordered: Vec<Candidate> = candidates.into_values().collect();
    ordered.sort_by(|a, b| hlc_order::compare(&a.hlc, &b.hlc));
    Ok(ordered)
}

fn held_to_retry(
    conn: &Connection,
    batch: &[ColumnChange],
    retry: Retry,
) -> Result<Vec<StoredGroup>> {
    match retry {
        Retry::All => store::all(conn),
        Retry::ForBatch => {
            if !store::any(conn)? {
                return Ok(Vec::new());
            }
            let mut groups = store::by_rows(conn, &store::row_keys(batch))?;
            groups.extend(store::by_reasons(conn, &CONSTRAINT_REASONS)?);
            // A group retried takes its whole scope along: released, it lets
            // the groups queued behind it through in the same call.
            let scopes: BTreeSet<String> = groups.iter().filter_map(|g| g.scope.clone()).collect();
            groups.extend(store::in_scopes(conn, &scopes)?);
            let mut seen = BTreeSet::new();
            groups.retain(|g| seen.insert(g.id));
            Ok(groups)
        }
    }
}

/// Splits `candidates` into the ones to write and the ones to hold now: for
/// the consumer's own reason, a missing table or column, or an earlier held
/// group of the same scope, held before or in this call. The policy comes
/// first, so it can answer `Refetch` for a group a missing column holds.
///
/// A group to hold that would cross its scope's limit is refused instead,
/// and so is every later new group of its origin (R7).
pub(crate) fn classify(
    conn: &Connection,
    candidates: Vec<Candidate>,
    options: &HoldOptions<'_>,
    budget: &mut Budget,
) -> Result<(Vec<Candidate>, Vec<Held>)> {
    let mut schemas = SchemaCache::default();
    let mut queues = ScopeQueues::new(&candidates);
    let mut ready = Vec::new();
    let mut held: Vec<Held> = Vec::new();
    for candidate in candidates {
        if budget.behind_refused(&candidate) {
            budget.refuse(candidate);
            continue;
        }
        let verdict = match policy_hold(conn, &candidate, options)? {
            Some(hold) => Some(hold),
            None => match missing_schema(conn, &candidate.changes, &mut schemas)? {
                Some(reason) => Some((reason, false)),
                None => (queues.behind_stored(conn, &candidate)?
                    || after_held(&candidate, &held).is_some())
                .then_some((HeldReason::AfterHeld, false)),
            },
        };
        match verdict {
            Some((reason, refetch)) => budget.hold(
                conn,
                Held {
                    candidate,
                    reason,
                    refetch,
                },
                &mut held,
            )?,
            None => ready.push(candidate),
        }
    }
    Ok((ready, held))
}

fn policy_hold(
    conn: &Connection,
    candidate: &Candidate,
    options: &HoldOptions<'_>,
) -> Result<Option<(HeldReason, bool)>> {
    let changes = candidate.plain_changes();
    let view = GroupView {
        origin: candidate.origin,
        hlc: &candidate.hlc,
        scope: candidate.scope.as_deref(),
        changes: &changes,
        held: candidate.stored.is_some(),
    };
    Ok(match options.policy.hold(conn, &view)? {
        Some(Hold::Reason(reason)) => Some((HeldReason::Policy(reason), false)),
        Some(Hold::Refetch) => Some((HeldReason::Refetch, true)),
        None => None,
    })
}

/// `AfterHeld` when this call holds an earlier group of the candidate's
/// scope.
pub(crate) fn after_held(candidate: &Candidate, held: &[Held]) -> Option<HeldReason> {
    let scope = candidate.scope.as_deref()?;
    held.iter()
        .any(|h| {
            h.candidate.scope.as_deref() == Some(scope)
                && hlc_order::compare(&h.candidate.hlc, &candidate.hlc) == Ordering::Less
        })
        .then_some(HeldReason::AfterHeld)
}

/// The earliest held group of each scope that this call does not retry: a
/// candidate of the scope with a later HLC waits behind it.
struct ScopeQueues {
    retried: BTreeSet<i64>,
    earliest: HashMap<String, Option<String>>,
}

impl ScopeQueues {
    fn new(candidates: &[Candidate]) -> Self {
        Self {
            retried: candidates
                .iter()
                .filter_map(|c| c.stored.as_ref().map(|s| s.0))
                .collect(),
            earliest: HashMap::new(),
        }
    }

    fn behind_stored(&mut self, conn: &Connection, candidate: &Candidate) -> Result<bool> {
        let Some(scope) = candidate.scope.as_deref() else {
            return Ok(false);
        };
        if !self.earliest.contains_key(scope) {
            let earliest = store::hlcs_in_scope(conn, scope)?
                .into_iter()
                .filter(|(id, _)| !self.retried.contains(id))
                .map(|(_, hlc)| hlc)
                .min_by(|a, b| hlc_order::compare(a, b));
            self.earliest.insert(scope.to_string(), earliest);
        }
        Ok(self.earliest[scope]
            .as_deref()
            .is_some_and(|earliest| hlc_order::compare(earliest, &candidate.hlc) == Ordering::Less))
    }
}

#[derive(Default)]
struct SchemaCache(HashMap<String, Vec<ColumnInfo>>);

impl SchemaCache {
    fn get(&mut self, conn: &Connection, table: &str) -> Result<&[ColumnInfo]> {
        if !self.0.contains_key(table) {
            let schema = get_table_schema(conn, table)?;
            self.0.insert(table.to_string(), schema);
        }
        Ok(&self.0[table])
    }
}

/// `MissingTable` or `MissingColumn` for the first change that writes what
/// this store does not have; a delete-log entry also needs the table it
/// deletes from. A table without CRDT metadata, a reserved or a
/// `_no_sync` column are final skips of the write path, not reasons to hold.
fn missing_schema(
    conn: &Connection,
    changes: &[(usize, ColumnChange)],
    schemas: &mut SchemaCache,
) -> Result<Option<HeldReason>> {
    let plain: Vec<ColumnChange> = changes.iter().map(|(_, c)| c.clone()).collect();
    for (_, change) in changes {
        if change.table_name == DELETED_ROWS_TABLE {
            if let Some((target, _)) = store::delete_target(&plain, &change.row_pks) {
                if schemas.get(conn, &target)?.is_empty() {
                    return Ok(Some(HeldReason::MissingTable(target)));
                }
            }
        }
        let schema = schemas.get(conn, &change.table_name)?;
        if schema.is_empty() {
            return Ok(Some(HeldReason::MissingTable(change.table_name.clone())));
        }
        let synced = schema.iter().any(|c| c.name == HLC_TIMESTAMP_COLUMN)
            && schema.iter().any(|c| c.name == COLUMN_HLCS_COLUMN);
        if synced
            && !change.column_name.ends_with("_no_sync")
            && !schema.iter().any(|c| c.name == change.column_name)
        {
            return Ok(Some(HeldReason::MissingColumn {
                table: change.table_name.clone(),
                column: change.column_name.clone(),
            }));
        }
    }
    Ok(None)
}
