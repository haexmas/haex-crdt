//! Signing the columns a local write stamps (spec 003).

pub(crate) mod commit;
pub(crate) mod json;
pub(crate) mod pending;
pub(crate) mod udf;

/// Starts the mark a migration of an open stores in place of a signature. The
/// open signs these values after the bootstrap hook; a scan refuses them like
/// values without a signature.
pub(crate) const UNSIGNED_MARK_PREFIX: &str = "haex-crdt:unsigned:";

/// Whether `sig` is such a mark.
pub(crate) fn is_unsigned_mark(sig: &serde_json::Value) -> bool {
    sig.as_str()
        .is_some_and(|sig| sig.starts_with(UNSIGNED_MARK_PREFIX))
}

/// Measurement only (feature `test-support`): while set, local writes sign
/// nothing, so a cost test can time the same write with and without the
/// crate's signing (spec 003, SC-005). A store written this way cannot be
/// scanned. Process-wide.
#[cfg(feature = "test-support")]
static SIGNING_DISABLED_FOR_COST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Turns local signing off or on for the whole process; see
/// [`SIGNING_DISABLED_FOR_COST`]. Only for measuring the crate's cost.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn disable_signing_for_cost_measurement(disabled: bool) {
    SIGNING_DISABLED_FOR_COST.store(disabled, std::sync::atomic::Ordering::Relaxed);
}

/// Whether local signing is switched off for a cost measurement.
#[inline]
pub(crate) fn signing_disabled() -> bool {
    #[cfg(feature = "test-support")]
    {
        SIGNING_DISABLED_FOR_COST.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(feature = "test-support"))]
    {
        false
    }
}

#[cfg(test)]
mod tests;
