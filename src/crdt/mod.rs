//! CRDT layer: HLC service, SQL transformer, trigger installer, scanner,
//! cleanup and apply pipeline.

pub mod apply;
pub mod cleanup;
pub mod columns;
pub(crate) mod dropped;
pub mod hlc;
pub mod hlc_order;
pub mod hold;
pub mod insert_transformer;
pub(crate) mod metadata;
pub(crate) mod migration_clock;
pub mod progress;
pub(crate) mod resend;
pub mod scanner;
pub(crate) mod sign;
pub mod transformer;
pub mod trigger;
pub(crate) mod unique_index;
