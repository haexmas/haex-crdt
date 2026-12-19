//! Retrying every held group (FR-009 to FR-011).

use rusqlite::Connection;

use crate::crdt::apply::{run_batch, ApplyPolicy};
use crate::crdt::hlc::HlcService;
use crate::crdt::hold::classify::Retry;
use crate::crdt::hold::{store, GroupOutcome, HoldOptions};
use crate::error::Result;

/// Retries every held group in one transaction, scope by scope in HLC
/// order: a group still blocked holds the later groups of its scope.
/// Nothing to do, no transaction, when nothing is held.
pub(crate) fn retry_all(
    conn: &mut Connection,
    hlc: &HlcService,
    policy: &mut dyn ApplyPolicy,
    options: HoldOptions<'_>,
) -> Result<GroupOutcome> {
    if !store::any(conn)? {
        return Ok(GroupOutcome::default());
    }
    let outcome = run_batch(conn, Vec::new(), &[], hlc, policy, options, Retry::All)?;
    Ok(GroupOutcome {
        conflicts: outcome.conflicts,
        ..outcome.groups
    })
}

/// The retry after a migration or a schema-mode write, with its error as
/// text: it never fails the write that triggered it. `None` when nothing is
/// held.
pub(crate) fn after_schema_change(
    conn: &mut Connection,
    hlc: &HlcService,
    policy: &mut dyn ApplyPolicy,
    options: HoldOptions<'_>,
) -> Option<std::result::Result<GroupOutcome, String>> {
    match store::any(conn) {
        Ok(false) => None,
        Ok(true) => Some(retry_all(conn, hlc, policy, options).map_err(|e| e.to_string())),
        Err(error) => Some(Err(error.to_string())),
    }
}
