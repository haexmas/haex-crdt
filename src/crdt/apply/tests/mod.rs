//! Shared fixture + submodules for the apply-pipeline tests.
//!
//! Tests are split by concern so each file stays legible and under the
//! 500-LoC cap: `lww` covers the write loop, `sig` covers the preflight
//! contract, `delete` covers the delete-log fan-out + shadowing,
//! `reserved_columns` covers the columns apply refuses to accept from a
//! peer, `blob` covers BLOB values and keys across a scan → apply round
//! trip, `drift` covers the pre-transaction clock-drift gate, `policy`
//! covers the `ApplyPolicy` extension points themselves.

mod blob;
mod conflict;
mod constraint_retry;
mod constraint_values;
mod corrupt_meta;
mod delete;
mod delivery_clock;
mod drift;
mod legacy_row_lww;
mod lww;
mod merge;
mod merge_malformed;
mod merge_refused;
mod no_wedge;
mod policy;
mod reserved_columns;
mod sig;
mod sig_blob;
mod table_name_case;
mod unique_signer;

use std::time::Duration;

use rusqlite::functions::FunctionFlags;
use rusqlite::Connection;
use uhlc::NTP64;
use uuid::Uuid;

use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_TIMESTAMP_COLUMN,
    UUID_FUNCTION_NAME,
};
use crate::crdt::hlc::HlcService;
use crate::crdt::scanner::ColumnChange;
use crate::db::connection_context::ConnectionContext;
use crate::db::core::{install_tx_hlc_hooks, register_current_hlc_udf};
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_CRDT_DIRTY_TABLES};

pub(super) fn make_fixture() -> (Connection, HlcService, Uuid) {
    let dev = Uuid::new_v4();
    let hlc = HlcService::new_with_uuid(dev);
    let conn = Connection::open_in_memory().unwrap();
    setup_bookkeeping(&conn);
    register_udfs(&conn, hlc.clone());
    // As on a real store, the delete log carries its own triggers, which
    // stamp and sign every entry the delete trigger logs.
    let tx = conn.unchecked_transaction().unwrap();
    crate::crdt::trigger::setup_triggers_for_table(&tx, DELETED_ROWS_TABLE, false).unwrap();
    tx.commit().unwrap();
    (conn, hlc, dev)
}

pub(super) fn setup_bookkeeping(conn: &Connection) {
    conn.execute_batch(&format!(
        "CREATE TABLE {TABLE_CRDT_CONFIGS} (
             key TEXT PRIMARY KEY NOT NULL,
             value TEXT,
             type TEXT
         );
         CREATE TABLE {TABLE_CRDT_DIRTY_TABLES} (
             table_name TEXT PRIMARY KEY NOT NULL,
             last_modified TEXT
         );
         INSERT INTO {TABLE_CRDT_CONFIGS} (key, type, value)
         VALUES ('triggers_enabled', 'system', '1');
         CREATE TABLE {DELETED_ROWS_TABLE} (
             id TEXT PRIMARY KEY NOT NULL,
             table_name TEXT NOT NULL,
             row_pks TEXT NOT NULL,
             {HLC_TIMESTAMP_COLUMN} TEXT,
             {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}',
             {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .expect("bookkeeping");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0003_held_groups.sql"
    ))
    .expect("held groups");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0004_origin_progress.sql"
    ))
    .expect("origin progress");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0009_origin_progress_pending.sql"
    ))
    .expect("pending request");
    conn.execute_batch(include_str!("../../../db/migrations/sql/0005_resend.sql"))
        .expect("resend queue");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0006_resend_kept_against.sql"
    ))
    .expect("resend delete tracking");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0007_conflicts.sql"
    ))
    .expect("conflicts");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0008_merged_into.sql"
    ))
    .expect("merged into");
    conn.execute_batch(include_str!(
        "../../../db/migrations/sql/0010_dropped_columns.sql"
    ))
    .expect("dropped columns");
}

pub(super) fn register_udfs(conn: &Connection, hlc: HlcService) {
    let ctx = ConnectionContext::new();
    conn.create_scalar_function(
        UUID_FUNCTION_NAME,
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_INNOCUOUS,
        |_| Ok(Uuid::new_v4().to_string()),
    )
    .expect("gen_uuid");
    register_current_hlc_udf(conn, hlc, ctx.clone()).expect("current_hlc");
    crate::register_sign_column_udf(
        conn,
        std::sync::Arc::new(crate::TestSigner::new("local")),
        ctx.clone(),
    )
    .expect("haex_sign_column");
    install_tx_hlc_hooks(conn, ctx).expect("hooks");
}

pub(super) fn create_crdt_table(conn: &Connection, name: &str, extra_cols: &str) {
    let sep = if extra_cols.is_empty() { "" } else { "," };
    conn.execute_batch(&format!(
        "CREATE TABLE {name} (
             id TEXT PRIMARY KEY NOT NULL{sep} {extra_cols}
             , {HLC_TIMESTAMP_COLUMN} TEXT
             , {COLUMN_HLCS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
             , {COLUMN_SIGS_COLUMN} TEXT NOT NULL DEFAULT '{{}}'
         );"
    ))
    .unwrap_or_else(|e| panic!("create {name}: {e}"));
}

pub(super) fn change(
    table: &str,
    pk_id: &str,
    col: &str,
    hlc: &str,
    value: serde_json::Value,
) -> ColumnChange {
    resign(ColumnChange {
        table_name: table.to_string(),
        row_pks: format!(r#"{{"id":"{pk_id}"}}"#),
        column_name: col.to_string(),
        hlc_timestamp: hlc.to_string(),
        value,
        device_id: String::new(),
        sig: None,
        delivered_at: None,
    })
}

/// `change` signed by the fixtures' signer (`TestSigner::new("local")`), as
/// a peer of the store signs what it ships. A test that edits a change
/// signs it again with this.
pub(super) fn resign(mut change: ColumnChange) -> ColumnChange {
    use crate::signature::SignatureProvider;
    let preimage = crate::crdt::apply::column_sig_preimage(&change);
    let sig = crate::TestSigner::new("local")
        .sign_column(&preimage)
        .unwrap();
    change.sig = Some(serde_json::json!(crate::db::core::value::encode_hex(&sig)));
    change
}

/// An HLC `offset` beyond the live wall clock, carrying `hlc`'s node id.
///
/// Every test value that has to sit on one side of
/// [`crate::MAX_REMOTE_HLC_DRIFT`] comes from here rather than from a
/// constant: a hardcoded "far future" HLC once rotted into tolerance
/// silently, and a hardcoded one would rot again the next time the
/// tolerance moves.
pub(super) fn hlc_ahead_of_now(hlc: &HlcService, offset: Duration) -> String {
    hlc_offset_from_now(hlc, NTP64::from(offset).as_u64() as i128)
}

/// The mirror of [`hlc_ahead_of_now`], for the one-sidedness of the gate:
/// `uhlc` never refuses a timestamp for lying in the past.
pub(super) fn hlc_behind_now(hlc: &HlcService, offset: Duration) -> String {
    hlc_offset_from_now(hlc, -(NTP64::from(offset).as_u64() as i128))
}

fn hlc_offset_from_now(hlc: &HlcService, offset_ntp: i128) -> String {
    // The node id has to come from a real timestamp: uhlc parses the id back
    // out of the string, and rejects one with a leading zero.
    let id = *hlc.new_timestamp().expect("timestamp").get_id();
    let shifted = (uhlc::system_time_clock().as_u64() as i128 + offset_ntp) as u64;
    format!("{shifted}/{id}")
}
