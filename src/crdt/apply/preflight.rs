//! Pre-transaction preflight — every check that can refuse a batch, run to
//! completion *before* [`super::apply_remote_changes`] opens its
//! transaction, per plan §4.2's all-or-nothing trust contract.
//!
//! [`preflight_batch`] is the whole phase. It runs the core's own checks,
//! then hands off to the policy's own batch-level veto:
//!
//! 1. **Identifier safety** — every change's `table_name` and `column_name`
//!    must be a safe SQL identifier, so everything downstream may build SQL
//!    without re-checking.
//! 2. **HLC validity and clock drift** — a complete HLC must parse and be
//!    plain digits on both sides of the `/`, and no change may carry an HLC
//!    further than [`MAX_REMOTE_HLC_DRIFT`] beyond local now.
//! 3. **[`crate::crdt::apply::ApplyPolicy::preflight`]** — the policy's own
//!    whole-batch check, with no transaction open yet.
//!    [`crate::crdt::apply::SignatureApplyPolicy`] runs
//!    [`SignatureProvider::on_before_apply`] here.
//!
//! Signatures are not a whole-batch check: the engine then asks
//! [`crate::crdt::apply::ApplyPolicy::verdicts`] for a [`Verdict`] per
//! change, still before the transaction opens, and refuses or holds only
//! the transaction groups whose changes do not verify (spec 003, FR-005 to
//! FR-009).
//!
//! # What a consumer may rely on
//!
//! An `Err` from any of the three means **nothing was written** — not
//! "written, then rolled back". No transaction exists yet at that point, so
//! there is no partial state to reconcile, no rollback to depend on, and no
//! window in which a crash could expose a half-applied batch. That is what
//! makes quarantine-and-retry safe: a consumer can park the refused batch,
//! ask the user, and resubmit it verbatim later without first inspecting
//! local state to work out how far the previous attempt got.
//!
//! Adding a new whole-batch check means adding it here, not to the write
//! loop, so that guarantee keeps holding.
//!
//! # Why signatures are not verified inline
//!
//! Verifying as each column is about to be written would let earlier writes
//! land before a later verification failure aborts the batch. The
//! transaction's rollback would then be doing the crate's crash-safety work
//! — correct, but a bad shape: the [`SignatureProvider::verify_column`]
//! calls would happen while the DB is being mutated, and any timing- or
//! trace-based side effect a real provider might emit would refer to a
//! partly-applied state that never lands.
//!
//! Verifying up front also lets a refusal name the offending change by its
//! batch index ([`crate::RefusalReason::Signature`]) without the caller
//! having to correlate against an interleaved apply log.

use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::preimage::{column_sig_preimage, legacy_column_sig_preimage};
use crate::crdt::hlc::{remote_hlc_drift, MAX_REMOTE_HLC_DRIFT};
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::is_safe_identifier;
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};
use crate::signature::{RemoteChanges, SignatureProvider, Verdict};
use std::str::FromStr;
use uhlc::Timestamp;

/// Run the whole pre-transaction phase over `changes`, returning the first
/// refusal. See the module docs for the phases and for what an `Err` from
/// this function guarantees to the caller.
pub fn preflight_batch(changes: &RemoteChanges, policy: &mut dyn ApplyPolicy) -> Result<()> {
    check_identifiers_and_drift(changes)?;
    policy.preflight(changes)?;
    Ok(())
}

/// Phases 1 and 2: refuse identifier-unsafe, malformed, and
/// clock-implausible input at the crate boundary, per change, in batch order.
///
/// The two identifier checks come first, ahead of the drift check, because
/// they decide whether the change is even well-formed enough to be talked
/// about in a SQL statement; reading a clock to reject a change whose table
/// name could not be quoted anyway would be answering the wrong question.
fn check_identifiers_and_drift(changes: &[ColumnChange]) -> Result<()> {
    for change in changes {
        if !is_safe_identifier(&change.table_name) {
            return Err(DatabaseError::ValidationError {
                reason: format!(
                    "Invalid table name '{}' in remote change",
                    change.table_name
                ),
            }
            .into());
        }
        if !is_safe_identifier(&change.column_name) {
            return Err(DatabaseError::ValidationError {
                reason: format!(
                    "Invalid column name '{}' in table '{}'",
                    change.column_name, change.table_name
                ),
            }
            .into());
        }
        check_hlc(&change.hlc_timestamp)?;
        // The delivery stamp decides the origin a group is held and
        // progressed under, so it must name one (spec 003, R6).
        if let Some(delivered_at) = &change.delivered_at {
            if !delivered_at.contains('/') {
                return Err(Error::Hlc(format!(
                    "Invalid delivery HLC '{delivered_at}': it names no origin"
                )));
            }
            check_hlc(delivered_at)?;
        }
    }
    Ok(())
}

/// Refuses an HLC that is malformed or drifts too far from the local clock.
fn check_hlc(hlc: &str) -> Result<()> {
    // A complete HLC must pass uhlc's parser before it can reach the
    // write loop. The numeric comparator intentionally has a forgiving
    // fallback for malformed strings, but that fallback can rank a
    // malformed full timestamp as newest while `advance_past_remote`
    // rejects it after the transaction commits. Both parts must also be
    // plain ASCII digits: uhlc's integer parsers accept a leading `+`,
    // which the comparator reads as malformed (zero), so one string
    // would mean two different instants.
    if let Some((time, node)) = hlc.split_once('/') {
        let plain = |part: &str, digit: fn(&u8) -> bool| {
            !part.is_empty() && part.bytes().all(|b| digit(&b))
        };
        let error = if !plain(time, u8::is_ascii_digit) || !plain(node, u8::is_ascii_hexdigit) {
            Some("a part is not plain digits".to_string())
        } else {
            Timestamp::from_str(hlc)
                .err()
                .map(|error| format!("{error:?}"))
        };
        if let Some(error) = error {
            return Err(Error::Hlc(format!(
                "Invalid remote HLC timestamp '{hlc}': {error}"
            )));
        }
    }

    // Clock-drift gate. Beyond the tolerance an HLC is not a reading of
    // anybody's clock, so the batch's LWW ordering is meaningless and
    // there is nothing in it worth salvaging — refuse the whole call
    // rather than skip the change. Refusing from here, before the
    // transaction is opened, is also what stops the post-commit
    // `advance_past_remote` in the engine from being a drift risk:
    // every HLC that reaches it has already cleared this gate against
    // the same clock.
    //
    // Strings without the full `<time>/<node>` shape are deliberately not
    // refused here. Drift is undefined for them; row selection treats
    // them as ancient and skips them before the clock-folding path.
    if let Some(drift) = remote_hlc_drift(hlc) {
        if drift > MAX_REMOTE_HLC_DRIFT {
            return Err(Error::RemoteHlcDriftTooLarge {
                hlc: hlc.to_string(),
                drift,
                limit: MAX_REMOTE_HLC_DRIFT,
            });
        }
    }
    Ok(())
}

/// The [`Verdict`] for every change, in batch order: a change without a
/// signature (or with a JSON `null`) is [`Verdict::Invalid`] without asking
/// the provider; one with a signature is checked over its signed data, and
/// over the one older format the crate still accepts before it counts as
/// invalid.
pub fn verify_all_signatures(
    changes: &[ColumnChange],
    provider: &dyn SignatureProvider,
) -> Vec<Verdict> {
    changes
        .iter()
        .map(|change| {
            let Some(sig) = change.sig.as_ref().filter(|sig| !sig.is_null()) else {
                return Verdict::Invalid;
            };
            match provider.verify_column(&column_sig_preimage(change), sig) {
                Verdict::Invalid => legacy_column_sig_preimage(change)
                    .map(|legacy| provider.verify_column(&legacy, sig))
                    .unwrap_or(Verdict::Invalid),
                verdict => verdict,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
