//! Keeps cells of an unknown signer out of a held group (spec 014).
//!
//! Peers can deliver different cells of one group. Joined to a held group of
//! a trusted signer, a cell of an unknown one would keep it waiting for good,
//! and the whole group would go once that cell turns out to be invalid. Such
//! a cell is left out and its delivery requested again; the trusted cells
//! that came with it are kept.

use std::collections::HashMap;

use rusqlite::Connection;
use uuid::Uuid;

use crate::crdt::apply::{canonical_row_key, check_verdict_count, ApplyPolicy};
use crate::crdt::hold::classify::{scope_of, Candidate};
use crate::crdt::hold::{store, HoldOptions};
use crate::crdt::scanner::ColumnChange;
use crate::error::Result;
use crate::signature::Verdict;

/// Cells of one delivery that were neither applied nor held.
pub(crate) struct LeftOut {
    pub origin: Uuid,
    pub hlc: String,
    pub scope: Option<String>,
    pub cells: usize,
}

/// What makes two cells the same write: canonical row, column and HLC.
pub(crate) type CellIdentity = ((String, String), String, String);

pub(crate) fn cell_identity(change: &ColumnChange) -> CellIdentity {
    (
        canonical_row_key(&change.table_name, &change.row_pks)
            .unwrap_or_else(|| (change.table_name.clone(), change.row_pks.clone())),
        change.column_name.clone(),
        change.hlc_timestamp.clone(),
    )
}

/// Separates the cells of `candidate`, a batch group that is held already.
/// Returns what it left out, if anything. A group with an invalid cell is
/// refused as it is, and a requested fresh copy replaces the group whole.
///
/// A held group with a trusted cell keeps all its cells and takes the new
/// trusted ones. One of unknown signers only keeps to itself, and gives way to
/// trusted cells: they do not wait for it.
pub(crate) fn separate_unknown(
    conn: &Connection,
    policy: &mut dyn ApplyPolicy,
    options: &HoldOptions<'_>,
    candidate: &mut Candidate,
) -> Result<Option<LeftOut>> {
    if !candidate.in_batch
        || candidate.stored.is_none()
        || candidate.stored_refetch
        || !candidate.verdicts.contains(&Verdict::UnknownSigner)
        || candidate.verdicts.contains(&Verdict::Invalid)
    {
        return Ok(None);
    }
    let Some(group) = store::find(conn, candidate.origin, &candidate.hlc)? else {
        return Ok(None);
    };
    let verdicts = policy.verdicts(&group.changes)?;
    check_verdict_count(&verdicts, group.changes.len())?;
    let held_trusted = verdicts.contains(&Verdict::Valid);
    let new_trusted = candidate.verdicts[..candidate.received_len].contains(&Verdict::Valid);
    let stored: HashMap<CellIdentity, (ColumnChange, Verdict)> = group
        .changes
        .into_iter()
        .zip(verdicts)
        // A copy that became invalid is worth no more than a missing one.
        .filter(|(_, verdict)| *verdict != Verdict::Invalid)
        .map(|(change, verdict)| (cell_identity(&change), (change, verdict)))
        .collect();
    if stored.is_empty() {
        return Ok(None);
    }

    let received_len = candidate.received_len;
    let cells = std::mem::take(&mut candidate.changes)
        .into_iter()
        .zip(std::mem::take(&mut candidate.indices))
        .zip(std::mem::take(&mut candidate.verdicts));
    candidate.received_len = 0;
    let mut left_out = 0;
    for (at, ((change, index), verdict)) in cells.enumerate() {
        let received = at < received_len;
        let mut replaced = false;
        let (change, verdict) = match stored.get(&cell_identity(&change)) {
            // The held copy stays when the batch cannot vouch for its own. Of
            // two copies of unknown signers, either may be the genuine one.
            Some((held, held_verdict)) if verdict == Verdict::UnknownSigner => {
                replaced = *held_verdict == Verdict::UnknownSigner && *held != change;
                (held.clone(), *held_verdict)
            }
            _ if received && verdict == Verdict::UnknownSigner => {
                left_out += 1;
                continue;
            }
            _ => (change, verdict),
        };
        let gives_way = verdict == Verdict::UnknownSigner && !held_trusted && new_trusted;
        left_out += usize::from(replaced || gives_way);
        if gives_way {
            continue;
        }
        candidate.received_len += usize::from(received);
        candidate.changes.push(change);
        candidate.indices.push(index);
        candidate.verdicts.push(verdict);
    }
    candidate.scope = scope_of(&candidate.changes, options);
    candidate.stored_bytes = if group.scope == candidate.scope {
        group.bytes
    } else {
        0
    };
    Ok((left_out > 0).then(|| LeftOut {
        origin: candidate.origin,
        hlc: candidate.hlc.clone(),
        scope: candidate.scope.clone(),
        cells: left_out,
    }))
}
