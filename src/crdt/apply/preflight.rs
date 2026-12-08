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
//!    [`crate::crdt::apply::SignatureApplyPolicy`] reproduces today's
//!    `SignatureProvider`-based sequence exactly:
//!    [`SignatureProvider::on_before_apply`] then [`verify_all_signatures`].
//!
//! # What a consumer may rely on
//!
//! An `Err` from any of the four means **nothing was written** — not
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
//! Verifying up front also lets
//! [`crate::error::Error::SignatureVerificationFailed`] name the offending
//! change by index without the caller having to correlate against an
//! interleaved apply log.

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
        // A complete HLC must pass uhlc's parser before it can reach the
        // write loop. The numeric comparator intentionally has a forgiving
        // fallback for malformed strings, but that fallback can rank a
        // malformed full timestamp as newest while `advance_past_remote`
        // rejects it after the transaction commits. Both parts must also be
        // plain ASCII digits: uhlc's integer parsers accept a leading `+`,
        // which the comparator reads as malformed (zero), so one string
        // would mean two different instants.
        if let Some((time, node)) = change.hlc_timestamp.split_once('/') {
            let plain = |part: &str, digit: fn(&u8) -> bool| {
                !part.is_empty() && part.bytes().all(|b| digit(&b))
            };
            let error = if !plain(time, u8::is_ascii_digit) || !plain(node, u8::is_ascii_hexdigit) {
                Some("a part is not plain digits".to_string())
            } else {
                Timestamp::from_str(&change.hlc_timestamp)
                    .err()
                    .map(|error| format!("{error:?}"))
            };
            if let Some(error) = error {
                return Err(Error::Hlc(format!(
                    "Invalid remote HLC timestamp '{}': {error}",
                    change.hlc_timestamp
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
        if let Some(drift) = remote_hlc_drift(&change.hlc_timestamp) {
            if drift > MAX_REMOTE_HLC_DRIFT {
                return Err(Error::RemoteHlcDriftTooLarge {
                    hlc: change.hlc_timestamp.clone(),
                    drift,
                    limit: MAX_REMOTE_HLC_DRIFT,
                });
            }
        }
    }
    Ok(())
}

/// Verify every `sig`-carrying change in `changes` against the provider,
/// in list order. Returns the index of the first change whose sig fails
/// (mapped into [`Error::SignatureVerificationFailed`]) or `Ok(())` if all
/// signed changes verify.
///
/// Changes with `sig: None` are skipped — verify policy for absent
/// signatures is entirely the provider's business. `NoopSignatureProvider`
/// accepts absent sigs; a strict provider would raise on absence in
/// [`SignatureProvider::on_before_apply`] before this pass runs.
pub fn verify_all_signatures(
    changes: &[ColumnChange],
    provider: &dyn SignatureProvider,
) -> Result<()> {
    for (idx, change) in changes.iter().enumerate() {
        let Some(sig) = &change.sig else {
            continue;
        };
        let preimage = column_sig_preimage(change);
        let verified = provider.verify_column(&preimage, sig) == Verdict::Valid
            || legacy_column_sig_preimage(change)
                .is_some_and(|legacy| provider.verify_column(&legacy, sig) == Verdict::Valid);
        if !verified {
            return Err(Error::SignatureVerificationFailed {
                first_failed_change: idx,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
