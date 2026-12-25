//! The resend queue: columns this store ships again, unchanged, under a
//! delivery HLC of its own (spec 003, R9).
//!
//! A column lands here when the fan-out of a delete keeps its row (the
//! peers that applied the delete lost the row's older columns) and once
//! for every value on the signature upgrade. The scanner emits a queued
//! column as its row holds it now: value, own HLC and signature, plus
//! `delivered_at`. An entry is never needed for correctness once every
//! peer's cursor for this store is past its delivery HLC, so it is pruned
//! with the delete log's retention, and when its row is deleted.
//!
//! An entry queued while a store opens has no delivery HLC yet: it is
//! stored empty and assigned by [`assign_deliveries`] before anything scans.

mod store;

#[cfg(test)]
pub(crate) use store::Entry;
pub(crate) use store::{
    assign_deliveries, delivery_of, due, prune, queue_kept_against, queue_local_write, remove_row,
};

#[cfg(test)]
mod tests;
