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

mod store;

pub(crate) use store::{due, prune, remove_row};
#[allow(unused_imports)] // the delete fan-out queues from the next commit on
pub(crate) use store::{queue, Entry};

#[cfg(test)]
mod tests;
