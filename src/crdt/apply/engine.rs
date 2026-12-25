//! Apply-remote-changes entry point (plan §4.2).
//!
//! One `apply_remote_changes` call has a preflight phase and one atomic write
//! transaction. The HLC advance happens after that transaction commits and
//! may therefore return an error after the batch has landed:
//!
//! ```text
//! preflight_batch(&changes, policy)?         // no transaction open yet
//! policy.verdicts(&changes)?                 // one Verdict per change
//! with_fk_disabled(conn):
//!     IMMEDIATE tx {
//!         disable triggers
//!         policy.begin(tx, &changes)
//!         gather: the batch's transaction groups, plus the held groups the
//!             batch can complete (spec 002, research R3)
//!         classify: refuse a group with an invalid signature, hold one
//!             with an unknown signer (spec 003); hold a group the hold
//!             policy holds, that writes a missing table or column, or
//!             whose scope holds an earlier one
//!         savepoint, then the rest's row groups, HLC-ordered, in three
//!         phases, each with a freshly loaded delete-shadow map
//!         (`attempt.rs`):
//!             1. delete-log groups
//!             (then: propagate the inbound delete-log entries whose row
//!              exists and is not one the batch updates, freeing their
//!              UNIQUE values)
//!             2. groups updating a row this batch deletes
//!             (then: propagate the other inbound delete-log entries into
//!              the target tables, seeing phase 2's row HLCs; the columns
//!              of a row a delete loses to are queued for resend, see
//!              `resurrect`)
//!             3. every other group
//!             (then: propagate the entries for a row this store lacks
//!              that no write of the batch spells as they do; a write
//!              spelling the key differently, equal under the table's
//!              collation, may have created it)
//!         per row group:
//!             core structural checks + eligibility classification
//!             policy.prepare_row(tx, row) -> RowDecision
//!             LWW-filter + same-batch-supersede the accepted columns
//!             delete-shadow check (insert path)
//!             INSERT (savepoint) or UPDATE (savepoint)
//!             policy.after_row(tx, written) on a successful write
//!             on a NOT NULL or CHECK violation: policy.on_constraint
//!         end of each phase: retry the writes a UNIQUE or PRIMARY KEY
//!         constraint refused while a round lands one, then
//!         policy.on_constraint for each still refused (see `phase.rs`)
//!         on ConstraintDecision::Hold: roll back to the savepoint, hold
//!             every group of that row, run the phases again without them
//!         settle: store the held groups, remove the released ones, raise
//!             the per-origin progress
//!         policy.before_commit(tx, &changes, &outcome)
//!         persist max_accepted_hlc (so a restart cannot reissue it)
//!         enable triggers
//!         commit
//!     }
//!     hlc_service.advance_past_remote(max_accepted_hlc)
//! ```
//!
//! Every skip goes into an [`ApplyReport`] counter, and — since the
//! `ApplyPolicy` widening — into [`ApplyOutcome::skipped`] by original batch
//! index. No silent drops.

use std::collections::HashSet;

use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::Value as JsonValue;

use crate::crdt::apply::attempt::write_ready;
use crate::crdt::apply::conflict;
use crate::crdt::apply::delete_propagation::DeleteShadowMap;
use crate::crdt::apply::forward::forward_resends;
use crate::crdt::apply::grouping::build_pk_where_from_map;
use crate::crdt::apply::phase::{fold_resend_deliveries, PlannedWrite};
use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::policy_types::{IndexedChange, RowDecision, RowInput};
use crate::crdt::apply::preflight::preflight_batch;
use crate::crdt::apply::report::{ApplyOutcome, SkipReason, SkippedChange};
use crate::crdt::apply::row::{
    cell_hlcs, classify_eligibility, data_columns, fetch_existing_hlcs, fetch_existing_values,
    insert_shadowed, max_hlc, select_staged_columns, skip_whole_group,
};
use crate::crdt::cleanup::with_fk_disabled;
use crate::crdt::columns::{COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, HLC_TIMESTAMP_COLUMN};
use crate::crdt::dropped;
use crate::crdt::hlc::{hlc_is_newer, HlcService};
use crate::crdt::hold::budget::Budget;
use crate::crdt::hold::classify::{classify, gather, Retry};
use crate::crdt::hold::separate::separate_unknown;
use crate::crdt::hold::settle::settle;
use crate::crdt::hold::HoldOptions;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::get_table_schema;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};
use crate::signature::{RemoteChanges, Verdict};
use crate::table_names::TABLE_CRDT_CONFIGS;

/// Apply a batch of remote column changes atomically, with the default
/// [`HoldOptions`]: no hold policy, default limits. See
/// [`apply_remote_changes_with`].
pub fn apply_remote_changes(
    conn: &mut Connection,
    changes: RemoteChanges,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
) -> Result<ApplyOutcome> {
    apply_remote_changes_with(conn, changes, hlc_service, policy, HoldOptions::default())
}

/// Apply a batch of remote column changes atomically. See the module docs
/// for the sequence and the plan §4.2 trust contract, and `policy.rs` for
/// the extension points and their usage contract. `options` sets what the
/// store may hold of groups that cannot apply yet (spec 002).
///
/// Changes form transaction groups by their delivery HLC
/// ([`crate::ColumnChange::delivery_hlc`]). A group with a change that does
/// not verify is refused, or held while its signer is unknown; the rest of
/// the batch applies (spec 003).
pub fn apply_remote_changes_with(
    conn: &mut Connection,
    changes: RemoteChanges,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    options: HoldOptions<'_>,
) -> Result<ApplyOutcome> {
    // Every check that can refuse this batch runs here, to completion,
    // before a transaction exists — so a refusal provably wrote nothing.
    preflight_batch(&changes, policy)?;
    // So do the signature checks; they refuse or hold single groups.
    let verdicts = policy.verdicts(&changes)?;
    check_verdict_count(&verdicts, changes.len())?;
    run_batch(
        conn,
        changes,
        &verdicts,
        hlc_service,
        policy,
        options,
        Retry::ForBatch,
    )
}

/// A policy must answer one verdict per change.
pub(crate) fn check_verdict_count(verdicts: &[Verdict], changes: usize) -> Result<()> {
    if verdicts.len() == changes {
        return Ok(());
    }
    Err(DatabaseError::ValidationError {
        reason: format!(
            "apply policy returned {} signature verdicts for {changes} changes",
            verdicts.len()
        ),
    }
    .into())
}

/// The transaction of an apply call or a retry, after the preflight: gather
/// the batch's groups and the held groups `retry` names, hold what cannot
/// apply, write the rest, record it all. See the module docs.
pub(crate) fn run_batch(
    conn: &mut Connection,
    changes: RemoteChanges,
    verdicts: &[Verdict],
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    options: HoldOptions<'_>,
    retry: Retry,
) -> Result<ApplyOutcome> {
    let mut outcome = ApplyOutcome::default();
    // The clock must cover what landed, not what arrived.
    let mut max_accepted_hlc: Option<String> = None;

    with_fk_disabled(conn, |conn| -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        toggle_triggers(&tx, "0")?;
        policy.begin(&tx, &changes)?;

        let mut candidates = gather(&tx, &changes, retry, &options)?;
        let mut budget = Budget::new(options.limits);
        // A batch group carries the verdicts its changes got before the
        // transaction; a held group a retry tries again is verified anew,
        // since the provider may have learned or revoked its signer.
        for candidate in &mut candidates {
            let received = candidate.received_len;
            candidate.verdicts = candidate.indices[..received]
                .iter()
                .map(|&i| verdicts[i])
                .collect();
            if received < candidate.changes.len() {
                let fresh = if received == 0 {
                    policy.verdicts(&candidate.changes)?
                } else {
                    policy.verdicts(&candidate.changes[received..].to_vec())?
                };
                check_verdict_count(&fresh, candidate.changes.len() - received)?;
                candidate.verdicts.extend(fresh);
            }
            let left_out = separate_unknown(&tx, policy, &options, candidate)?;
            budget.left_out.extend(left_out);
        }
        let (mut ready, mut held) = classify(&tx, candidates, &options, &mut budget)?;
        let clock = HlcService::load_last_timestamp(&tx).map_err(DatabaseError::from)?;
        let (written, max) =
            write_ready(&tx, hlc_service, policy, &mut ready, &mut held, &mut budget)?;
        outcome = written;
        conflict::keep_open(&tx, &mut outcome.conflicts)?;
        max_accepted_hlc = max;
        fold_resend_deliveries(&ready, &outcome, &mut max_accepted_hlc);
        forward_resends(&tx, hlc_service, &ready, &outcome, clock.as_ref())?;
        settle(&tx, &ready, &held, &budget, &mut outcome)?;
        // Retried groups receive internal indices after the caller's batch.
        // Keep their aggregate counters, but do not expose synthetic indices
        // through the policy hook or the public outcome.
        outcome
            .skipped
            .retain(|skipped| skipped.input_index < changes.len());

        policy.before_commit(&tx, &changes, &outcome)?;
        if let Some(hlc) = &max_accepted_hlc {
            HlcService::persist_remote_timestamp(&tx, hlc).map_err(DatabaseError::from)?;
        }
        toggle_triggers(&tx, "1")?;
        tx.commit()?;
        Ok(())
    })?;

    // Runs after the commit, so an `Err` here does not mean nothing landed —
    // see `Error::PostCommitClockAdvance`.
    if let Some(hlc) = max_accepted_hlc {
        if let Err(source) = hlc_service.advance_past_remote(&hlc) {
            return Err(Error::PostCommitClockAdvance {
                outcome: Box::new(outcome),
                source,
            });
        }
    }

    Ok(outcome)
}

/// Sets the `triggers_enabled` gate every CRDT trigger consults to `value`
/// (`'0'` or `'1'`).
pub(crate) fn toggle_triggers(tx: &Transaction<'_>, value: &str) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value) \
             VALUES ('triggers_enabled', 'system', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = ?1"
        ),
        [value],
    )?;
    Ok(())
}

/// Runs the core's structural checks, the policy's `prepare_row`, LWW
/// selection and the delete-shadow check for one row group, and returns the
/// write to make, or `None` when nothing of the group is written. Every
/// skip on the way is recorded in `outcome`.
pub(super) fn plan_row_group<'g>(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    table_name: &'g str,
    row_pks_str: &'g str,
    group: &'g [(usize, &'g ColumnChange)],
    shadow: &DeleteShadowMap,
    outcome: &mut ApplyOutcome,
) -> Result<Option<PlannedWrite<'g>>> {
    let schema = get_table_schema(tx, table_name)?;
    if schema.is_empty() {
        // The classification held every group writing a missing table.
        return Err(vanished(table_name, None));
    }
    if !schema.iter().any(|c| c.name == HLC_TIMESTAMP_COLUMN)
        || !schema.iter().any(|c| c.name == COLUMN_HLCS_COLUMN)
    {
        skip_whole_group(outcome, group, SkipReason::MissingCrdtMetadata);
        return Ok(None);
    }

    let row_pks: serde_json::Map<String, JsonValue> = match serde_json::from_str(row_pks_str) {
        Ok(m) => m,
        Err(_) => {
            skip_whole_group(outcome, group, SkipReason::InvalidRowIdentity);
            return Ok(None);
        }
    };

    let expected_pks: HashSet<&str> = schema
        .iter()
        .filter(|c| c.is_pk)
        .map(|c| c.name.as_str())
        .collect();
    let provided_pks: HashSet<&str> = row_pks.keys().map(|k| k.as_str()).collect();
    if expected_pks.is_empty() || expected_pks != provided_pks {
        skip_whole_group(outcome, group, SkipReason::InvalidRowIdentity);
        return Ok(None);
    }

    let (where_clause, pk_values) = match build_pk_where_from_map(&row_pks) {
        Some(parts) => parts,
        None => {
            skip_whole_group(outcome, group, SkipReason::InvalidRowIdentity);
            return Ok(None);
        }
    };
    // A PK value that cannot be bound (a malformed `{"$blob_hex":…}` tag)
    // names no row, the same as unparseable `row_pks`.
    if ValueConverter::convert_params(&pk_values).is_err() {
        skip_whole_group(outcome, group, SkipReason::InvalidRowIdentity);
        return Ok(None);
    }

    let existing = fetch_existing_hlcs(tx, table_name, &where_clause, &pk_values)?;
    let row_exists = existing.is_some();
    let (current_row_hlc, column_hlcs) =
        existing.unwrap_or_else(|| (String::new(), serde_json::Map::new()));
    let column_hlcs = cell_hlcs(&data_columns(&schema), &current_row_hlc, column_hlcs);

    let existing_columns: HashSet<&str> = schema.iter().map(|c| c.name.as_str()).collect();
    let has_sigs_column = existing_columns.contains(COLUMN_SIGS_COLUMN);

    let indexed_changes: Vec<IndexedChange<'_>> = group
        .iter()
        .map(|(input_index, change)| IndexedChange {
            input_index: *input_index,
            change,
        })
        .collect();

    let mut eligible_indices: Vec<usize> = Vec::new();
    for (i, ic) in indexed_changes.iter().enumerate() {
        match classify_eligibility(&ic.change.column_name, &expected_pks) {
            Ok(()) if !existing_columns.contains(ic.change.column_name.as_str()) => {
                if dropped::contains(tx, table_name, &ic.change.column_name)? {
                    outcome.report.skipped_dropped_column += 1;
                    outcome.skipped.push(SkippedChange {
                        input_index: ic.input_index,
                        reason: SkipReason::DroppedColumn,
                    });
                    continue;
                }
                // The classification held every group writing a missing
                // column that could land.
                return Err(vanished(table_name, Some(&ic.change.column_name)));
            }
            Ok(()) => eligible_indices.push(i),
            Err(reason) => {
                match reason {
                    SkipReason::ReservedColumn => outcome.report.skipped_reserved_column += 1,
                    SkipReason::NoSyncColumn => outcome.report.skipped_no_sync_column += 1,
                    _ => unreachable!("classify_eligibility only returns the three column reasons"),
                }
                outcome.skipped.push(SkippedChange {
                    input_index: ic.input_index,
                    reason,
                });
            }
        }
    }

    let row_input = RowInput {
        table_name,
        row_pks_json: row_pks_str,
        row_pks: &row_pks,
        schema: &schema,
        exists: row_exists,
        changes: &indexed_changes,
        eligible_indices: &eligible_indices,
    };

    let decision = policy.prepare_row(tx, row_input)?;
    let decisions = match decision {
        RowDecision::Skip => {
            outcome.report.skipped_policy += eligible_indices.len();
            for &i in &eligible_indices {
                outcome.skipped.push(SkippedChange {
                    input_index: indexed_changes[i].input_index,
                    reason: SkipReason::Policy,
                });
            }
            return Ok(None);
        }
        RowDecision::Columns(decisions) => decisions,
    };

    let tie_columns = eligible_indices
        .iter()
        .map(|&i| indexed_changes[i].change.column_name.clone());
    let column_values = if row_exists {
        fetch_existing_values(tx, table_name, &where_clause, &pk_values, tie_columns)?
    } else {
        std::collections::HashMap::new()
    };
    let staged = select_staged_columns(
        table_name,
        decisions,
        &indexed_changes,
        &eligible_indices,
        &column_hlcs,
        &column_values,
        &mut outcome.report,
        &mut outcome.skipped,
    )?;

    if staged.is_empty() {
        return Ok(None);
    }

    let mut max_hlc_for_row = max_hlc(&staged);

    if !row_exists && insert_shadowed(table_name, &row_pks, &max_hlc_for_row, shadow) {
        outcome.report.skipped_shadowed_by_delete += staged.len();
        for s in &staged {
            outcome.skipped.push(SkippedChange {
                input_index: s.input_index,
                reason: SkipReason::ShadowedByDelete,
            });
        }
        return Ok(None);
    }

    if row_exists && hlc_is_newer(&current_row_hlc, &max_hlc_for_row) {
        max_hlc_for_row = current_row_hlc.clone();
    }

    let mut column_hlcs_after = column_hlcs.clone();
    for s in &staged {
        column_hlcs_after.insert(
            s.change.column_name.clone(),
            JsonValue::String(s.change.hlc_timestamp.clone()),
        );
    }
    let column_hlcs_json = serde_json::to_string(&column_hlcs_after).map_err(|source| {
        DatabaseError::SerializationError {
            context: "column HLCs".to_string(),
            source,
        }
    })?;

    Ok(Some(PlannedWrite {
        table_name,
        row_pks_json: row_pks_str,
        row_pks,
        schema,
        staged,
        column_hlcs_json,
        row_hlc: max_hlc_for_row,
        unique_clear_columns: Vec::new(),
        where_clause,
        pk_values,
        exists: row_exists,
        has_sigs_column,
        into_survivor: false,
    }))
}

/// A table or column the classification found and the write path does not:
/// nothing changes the schema between the two in one transaction, so this
/// is a broken invariant, not a peer's input.
fn vanished(table_name: &str, column: Option<&str>) -> Error {
    let what = match column {
        Some(column) => format!("column '{column}' of table '{table_name}'"),
        None => format!("table '{table_name}'"),
    };
    DatabaseError::ValidationError {
        reason: format!("the {what} disappeared while a remote batch was applied"),
    }
    .into()
}
