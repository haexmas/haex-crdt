//! Apply-remote-changes entry point (plan §4.2).
//!
//! One `apply_remote_changes` call has a preflight phase and one atomic write
//! transaction. The HLC advance happens after that transaction commits and
//! may therefore return an error after the batch has landed:
//!
//! ```text
//! preflight_batch(&changes, policy)?         // no transaction open yet
//! with_fk_disabled(conn):
//!     IMMEDIATE tx {
//!         disable triggers
//!         policy.begin(tx, &changes)
//!         row groups, HLC-ordered, in three phases, each with a freshly
//!         loaded delete-shadow map:
//!             1. delete-log groups
//!             2. groups updating a row this batch deletes
//!             (then: propagate inbound delete-log entries into the
//!              target tables, seeing phase 2's row HLCs; a row a delete
//!              loses to is stamped anew so it ships whole, see `resurrect`)
//!             3. every other group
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

use crate::crdt::apply::delete_propagation::{
    canonical_row_key, collect_inbound_delete_log_ids, collect_inbound_delete_targets,
    load_delete_shadow_map, propagate_deleted_rows_to_target_tables, DeleteShadowMap,
};
use crate::crdt::apply::grouping::{
    build_pk_where_from_map, group_by_hlc_key, group_by_row_key_hlc_ordered,
};
use crate::crdt::apply::phase::{run_phase, PlannedWrite};
use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::policy_types::{IndexedChange, RowDecision, RowInput};
use crate::crdt::apply::preflight::preflight_batch;
use crate::crdt::apply::report::{ApplyOutcome, SkipReason, SkippedChange};
use crate::crdt::apply::row::{
    classify_eligibility, fetch_existing_hlcs, insert_shadowed, max_hlc, select_staged_columns,
    skip_whole_group,
};
use crate::crdt::cleanup::with_fk_disabled;
use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
};
use crate::crdt::hlc::{hlc_is_newer, HlcService};
use crate::crdt::hold::HoldOptions;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::get_table_schema;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};
use crate::signature::RemoteChanges;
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
pub fn apply_remote_changes_with(
    conn: &mut Connection,
    changes: RemoteChanges,
    hlc_service: &HlcService,
    policy: &mut dyn ApplyPolicy,
    options: HoldOptions<'_>,
) -> Result<ApplyOutcome> {
    let _ = options;
    // Every check that can refuse this batch runs here, to completion,
    // before a transaction exists — so a refusal provably wrote nothing.
    preflight_batch(&changes, policy)?;

    // Tag every change with its position in the original, unfiltered batch
    // before any reordering, so `ApplyOutcome::skipped` can name it later.
    let indexed: Vec<(usize, ColumnChange)> = changes.iter().cloned().enumerate().collect();
    let ordered_indexed: Vec<(usize, ColumnChange)> =
        group_by_hlc_key(indexed, |(_, c)| c.hlc_timestamp.as_str())
            .into_iter()
            .flat_map(|(_hlc, group)| group.into_iter())
            .collect();
    let row_groups = group_by_row_key_hlc_ordered(
        ordered_indexed,
        |(_, c)| (c.table_name.clone(), c.row_pks.clone()),
        |(_, c)| c.hlc_timestamp.as_str(),
    );

    let mut outcome = ApplyOutcome::default();
    // The clock must cover what landed, not what arrived — see the
    // module-level rationale retained from before this widening.
    let mut max_accepted_hlc: Option<String> = None;

    with_fk_disabled(conn, |conn| -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        toggle_triggers(&tx, "0")?;
        policy.begin(&tx, &changes)?;

        // Delete-log rows land and fan out first, so a delete and an insert
        // reusing its UNIQUE value in one batch cannot collide; the shadow map
        // is reloaded afterwards so it covers the entries just written.
        let (log_groups, data_groups): (Vec<_>, Vec<_>) = row_groups
            .into_iter()
            .partition(|((table_name, _), _)| table_name == DELETED_ROWS_TABLE);

        let log_shadow = load_delete_shadow_map(&tx)?;
        run_phase(
            &tx,
            policy,
            &log_groups,
            &log_shadow,
            &mut outcome,
            &mut max_accepted_hlc,
        )?;

        let inbound_delete_ids = collect_inbound_delete_log_ids(&changes, &outcome);
        let delete_targets = collect_inbound_delete_targets(&tx, &inbound_delete_ids)?;
        let shadow = load_delete_shadow_map(&tx)?;
        let (target_updates, remaining_groups): (Vec<_>, Vec<_>) = data_groups
            .into_iter()
            .partition(|((table_name, row_pks), _)| {
                canonical_row_key(table_name, row_pks)
                    .is_some_and(|key| delete_targets.contains(&key))
            });

        // Apply updates to rows targeted by this batch's deletes first. The
        // fan-out then sees their final row HLC and preserves a newer update,
        // including the row's unchanged columns. Other writes wait until the
        // deletes have released any UNIQUE values they may reuse.
        run_phase(
            &tx,
            policy,
            &target_updates,
            &shadow,
            &mut outcome,
            &mut max_accepted_hlc,
        )?;

        propagate_deleted_rows_to_target_tables(
            &tx,
            hlc_service,
            policy,
            &inbound_delete_ids,
            &mut outcome.report,
        )?;

        let shadow = load_delete_shadow_map(&tx)?;
        run_phase(
            &tx,
            policy,
            &remaining_groups,
            &shadow,
            &mut outcome,
            &mut max_accepted_hlc,
        )?;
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
    group: &'g [(usize, ColumnChange)],
    shadow: &DeleteShadowMap,
    outcome: &mut ApplyOutcome,
) -> Result<Option<PlannedWrite<'g>>> {
    let schema = get_table_schema(tx, table_name)?;
    if schema.is_empty() {
        skip_whole_group(outcome, group, SkipReason::MissingTable);
        return Ok(None);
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
        match classify_eligibility(&ic.change.column_name, &existing_columns, &expected_pks) {
            Ok(()) => eligible_indices.push(i),
            Err(reason) => {
                match reason {
                    SkipReason::UnknownColumn => outcome.report.skipped_unknown_column += 1,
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

    let staged = select_staged_columns(
        table_name,
        decisions,
        &indexed_changes,
        &eligible_indices,
        &column_hlcs,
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
        where_clause,
        pk_values,
        exists: row_exists,
        has_sigs_column,
    }))
}
