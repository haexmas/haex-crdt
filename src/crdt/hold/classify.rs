//! The groups one apply call or retry works on, and which of them it holds
//! before writing anything (research R2, R3).

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::apply::canonical_row_key;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN};
use crate::crdt::dropped;
use crate::crdt::hlc::hlc_origin;
use crate::crdt::hlc_order;
use crate::crdt::hold::budget::Budget;
use crate::crdt::hold::separate::cell_identity;
use crate::crdt::hold::store::{self, StoredGroup};
use crate::crdt::hold::{GroupView, HeldReason, Hold, HoldOptions};
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::{get_table_schema, ColumnInfo};
use crate::error::Result;
use crate::signature::Verdict;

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
    /// The group's changes.
    pub changes: Vec<ColumnChange>,
    /// The index of each change, beside it: its position in the batch, or
    /// for a retried held group one past the batch and counting on.
    pub indices: Vec<usize>,
    /// Only this prefix carries caller indices and preflight verdicts.
    pub received_len: usize,
    /// Bytes already charged to the current scope.
    pub stored_bytes: usize,
    /// The stored group, when it was held before this call.
    pub stored: Option<(i64, HeldReason)>,
    /// The scope it is stored under.
    pub stored_scope: Option<String>,
    /// Its refetch marker, retained when a retry has no replacement copy.
    pub stored_refetch: bool,
    /// Whether the group arrived in this call's batch.
    pub in_batch: bool,
    /// The signature verdict of each change, beside it (spec 003). Filled
    /// by the engine after [`gather`].
    pub verdicts: Vec<Verdict>,
}

impl Candidate {
    /// The changes with their indices, for the write.
    pub fn indexed(&self) -> impl Iterator<Item = (usize, &ColumnChange)> + '_ {
        self.indices.iter().copied().zip(self.changes.iter())
    }
}

/// A candidate the call holds, with why, and whether it is marked for a
/// fresh copy.
pub(crate) struct Held {
    pub candidate: Candidate,
    pub reason: HeldReason,
    pub refetch: bool,
    pub received: bool,
}

/// The scope of a group: the lowest scope name among its tables, so the
/// answer does not depend on the order of its changes.
pub(crate) fn scope_of(changes: &[ColumnChange], options: &HoldOptions<'_>) -> Option<String> {
    let mut previous: Option<&str> = None;
    let mut lowest: Option<String> = None;
    for change in changes {
        // A group's changes come table by table: ask once per run.
        if previous == Some(change.table_name.as_str()) {
            continue;
        }
        previous = Some(&change.table_name);
        if let Some(scope) = options.policy.scope(&change.table_name) {
            if lowest.as_ref().is_none_or(|l| scope < *l) {
                lowest = Some(scope);
            }
        }
    }
    lowest
}

/// The batch's groups, and the held groups `retry` names, merged: a batch
/// group held already is one candidate carrying both. In HLC order.
///
/// Every apply call runs this, so it groups by index under the batch's own
/// HLC strings and copies each change once.
pub(crate) fn gather(
    conn: &Connection,
    batch: &[ColumnChange],
    retry: Retry,
    options: &HoldOptions<'_>,
) -> Result<Vec<Candidate>> {
    // One query instead of one per group when nothing is held, the common
    // case.
    let any_held = store::any(conn)?;
    let mut by_hlc: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, change) in batch.iter().enumerate() {
        // A resend is held, refused and progressed as the delivery of the
        // store that ships it (spec 003, R6).
        by_hlc.entry(change.delivery_hlc()).or_default().push(index);
    }
    let mut candidates = Vec::with_capacity(by_hlc.len());
    let mut next_index = batch.len();
    for (hlc, mut indices) in by_hlc {
        let origin = hlc_origin(hlc).unwrap_or_else(Uuid::nil);
        let stored_group = if any_held {
            store::find(conn, origin, hlc)?
        } else {
            None
        };
        let stored_refetch = stored_group.as_ref().is_some_and(|group| group.refetch);
        let received_len = indices.len();
        let mut changes: Vec<ColumnChange> = indices.iter().map(|&i| batch[i].clone()).collect();
        // Another peer can ship fewer cells under the same delivery HLC.
        // Only a requested refetch is a replacement (e.g. after a rename).
        if let Some(group) = stored_group.as_ref().filter(|g| !g.refetch) {
            let incoming: HashSet<_> = changes.iter().map(cell_identity).collect();
            changes.extend(
                group
                    .changes
                    .iter()
                    .filter(|c| !incoming.contains(&cell_identity(c)))
                    .cloned(),
            );
            let retained = changes.len() - received_len;
            indices.extend(next_index..next_index + retained);
            next_index += retained;
        }
        let scope = scope_of(&changes, options);
        let stored_bytes = stored_group
            .as_ref()
            .filter(|g| g.scope == scope)
            .map_or(0, |g| g.bytes);
        let stored_scope = stored_group.as_ref().and_then(|g| g.scope.clone());
        let stored = stored_group.map(|group| (group.id, group.reason));
        candidates.push(Candidate {
            origin,
            scope,
            stored_bytes,
            received_len,
            hlc: hlc.to_string(),
            changes,
            indices,
            stored,
            stored_scope,
            stored_refetch,
            in_batch: true,
            verdicts: Vec::new(),
        });
    }

    if any_held {
        let in_batch: HashSet<String> = candidates.iter().map(|c| c.hlc.clone()).collect();
        for group in held_to_retry(conn, batch, retry)? {
            if in_batch.contains(&group.hlc) {
                continue;
            }
            let indices = (next_index..next_index + group.changes.len()).collect();
            next_index += group.changes.len();
            // A dropped column can have taken the changes that set the scope. The
            // group is stored already, so moving it is not measured against the
            // limit of its new scope.
            let scope = scope_of(&group.changes, options);
            candidates.push(Candidate {
                origin: group.origin,
                received_len: 0,
                stored_bytes: group.bytes,
                stored_scope: group.scope,
                scope,
                hlc: group.hlc,
                changes: group.changes,
                indices,
                stored: Some((group.id, group.reason)),
                stored_refetch: group.refetch,
                in_batch: false,
                verdicts: Vec::new(),
            });
        }
    }
    candidates.sort_by(|a, b| hlc_order::compare(&a.hlc, &b.hlc));
    Ok(candidates)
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
            let mut seen: BTreeSet<i64> = groups.iter().map(|g| g.id).collect();
            loop {
                let scopes: BTreeSet<String> =
                    groups.iter().filter_map(|g| g.scope.clone()).collect();
                let mut rows = store::row_keys(batch);
                for group in &groups {
                    rows.extend(store::row_keys(&group.changes));
                    rows.extend(group.changes.iter().filter_map(|change| {
                        canonical_row_key(&change.table_name, &change.row_pks)
                    }));
                }
                let mut expanded = store::in_scopes(conn, &scopes)?;
                expanded.extend(store::by_rows(conn, &rows)?);
                let before = groups.len();
                groups.extend(expanded.into_iter().filter(|group| seen.insert(group.id)));
                if groups.len() == before {
                    return Ok(groups);
                }
            }
        }
    }
}

/// Splits `candidates` into the ones to write and the ones to hold now. A
/// group with a change whose signature is invalid is refused first, and one
/// with a signer the provider does not know is held as `UnknownSigner`
/// (spec 003). The rest is held for the consumer's own reason, a missing
/// table or column, or an earlier held group of the same scope, held before
/// or in this call. The policy comes first, so it can answer `Refetch` for
/// a group a missing column holds.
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
        // A change without a valid signature refuses its group, also one
        // held before: a security event, never applied, never held.
        if let Some(position) = candidate
            .verdicts
            .iter()
            .position(|v| *v == Verdict::Invalid)
        {
            let change = (position < candidate.received_len).then(|| candidate.indices[position]);
            budget.refuse_signature(candidate, change);
            continue;
        }
        if budget.behind_refused(&candidate) {
            budget.refuse(candidate);
            continue;
        }
        if candidate.verdicts.contains(&Verdict::UnknownSigner) {
            let keep_refetch = !candidate.in_batch && candidate.stored_refetch;
            let received = candidate.in_batch
                && (candidate.stored.is_none()
                    || !candidate.stored_refetch
                    || !candidate.verdicts[..candidate.received_len]
                        .contains(&Verdict::UnknownSigner));
            budget.hold(
                conn,
                Held {
                    candidate,
                    reason: HeldReason::UnknownSigner,
                    refetch: keep_refetch,
                    received,
                },
                &mut held,
            )?;
            continue;
        }
        let verdict = match policy_hold(conn, &candidate, options)? {
            Some(hold) => Some(hold),
            None => match missing_schema(conn, &candidate.changes, &mut schemas)? {
                Some(reason) => Some((reason, false)),
                None => (queues.behind_stored(conn, &candidate)?
                    || budget.after_held(&candidate, &held).is_some())
                .then_some((HeldReason::AfterHeld, false)),
            },
        };
        match verdict {
            Some((reason, refetch)) => {
                let keep_refetch = !candidate.in_batch && candidate.stored_refetch;
                let received = candidate.in_batch;
                budget.hold(
                    conn,
                    Held {
                        candidate,
                        reason,
                        refetch: refetch || keep_refetch,
                        received,
                    },
                    &mut held,
                )?;
            }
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
    let view = GroupView {
        origin: candidate.origin,
        hlc: &candidate.hlc,
        scope: candidate.scope.as_deref(),
        changes: &candidate.changes,
        held: candidate.stored.is_some(),
    };
    Ok(match options.policy.hold(conn, &view)? {
        Some(Hold::Reason(reason)) => Some((HeldReason::Policy(reason), false)),
        Some(Hold::Refetch) => Some((HeldReason::Refetch, true)),
        None => None,
    })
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

/// What [`missing_schema`] needs of a table, read once per call.
struct Shape {
    exists: bool,
    synced: bool,
    columns: HashSet<String>,
}

#[derive(Default)]
struct SchemaCache(HashMap<String, Shape>);

impl SchemaCache {
    fn get(&mut self, conn: &Connection, table: &str) -> Result<&Shape> {
        if !self.0.contains_key(table) {
            let schema: Vec<ColumnInfo> = get_table_schema(conn, table)?;
            let columns: HashSet<String> = schema.into_iter().map(|c| c.name).collect();
            let shape = Shape {
                // `PRAGMA table_info` also answers another letter case,
                // which every lookup by name would then miss.
                exists: !columns.is_empty()
                    && conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                        [table],
                        |row| row.get(0),
                    )?,
                synced: columns.contains(HLC_TIMESTAMP_COLUMN)
                    && columns.contains(COLUMN_HLCS_COLUMN),
                columns,
            };
            self.0.insert(table.to_string(), shape);
        }
        Ok(&self.0[table])
    }
}

/// `MissingTable` or `MissingColumn` for the first change that writes what
/// this store does not have; a delete-log entry also needs the table it
/// deletes from. A table without CRDT metadata, a reserved or a
/// `_no_sync` column and a column this store dropped are final skips of the
/// write path, not reasons to hold.
fn missing_schema(
    conn: &Connection,
    changes: &[ColumnChange],
    schemas: &mut SchemaCache,
) -> Result<Option<HeldReason>> {
    for change in changes {
        if change.table_name == DELETED_ROWS_TABLE {
            if let Some((target, _)) = store::delete_target(changes, &change.row_pks) {
                if !schemas.get(conn, &target)?.exists {
                    return Ok(Some(HeldReason::MissingTable(target)));
                }
            }
        }
        let shape = schemas.get(conn, &change.table_name)?;
        if !shape.exists {
            return Ok(Some(HeldReason::MissingTable(change.table_name.clone())));
        }
        if shape.synced
            && !change.column_name.ends_with("_no_sync")
            && !shape.columns.contains(&change.column_name)
            && !dropped::contains(conn, &change.table_name, &change.column_name)?
        {
            return Ok(Some(HeldReason::MissingColumn {
                table: change.table_name.clone(),
                column: change.column_name.clone(),
            }));
        }
    }
    Ok(None)
}
