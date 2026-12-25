//! The SQL of the CRDT triggers [`super::setup_triggers_for_table`] installs.

use crate::crdt::columns::{
    COLUMN_HLCS_COLUMN, COLUMN_SIGS_COLUMN, DELETED_ROWS_TABLE, HLC_FUNCTION_NAME,
    HLC_TIMESTAMP_COLUMN, SIGN_FUNCTION_NAME, UUID_FUNCTION_NAME,
};
use crate::crdt::migration_clock::{MIGRATED_HLC_FUNCTION, NEWEST_HLC_FUNCTION};
use crate::db::core::BLOB_HEX_TAG;
use crate::table_names::{TABLE_CRDT_CONFIGS, TABLE_CRDT_DIRTY_TABLES, TABLE_RESEND};

/// Generates the SQL for the AFTER INSERT CRDT trigger for `table_name`.
pub(super) fn generate_insert_trigger_sql(
    trigger_name: &str,
    table_name: &str,
    cols_to_track: &[String],
    primary_key_columns: &[String],
) -> String {
    let json_pairs: Vec<String> = cols_to_track
        .iter()
        .map(|col| format!("'{col}', NEW.\"{HLC_TIMESTAMP_COLUMN}\""))
        .collect();
    let json_object = if json_pairs.is_empty() {
        "'{}'".to_string()
    } else {
        format!("json_object({})", json_pairs.join(", "))
    };
    // Every stamped column gets its signature, or in a deferred transaction
    // none until the crate signs it before COMMIT: `json_patch` drops the
    // keys whose value is NULL.
    let row_hlc = format!("NEW.\"{HLC_TIMESTAMP_COLUMN}\"");
    let sigs = if cols_to_track.is_empty() {
        "'{}'".to_string()
    } else {
        let pairs: Vec<String> = cols_to_track
            .iter()
            .map(|col| {
                format!(
                    "'{col}', {}",
                    sign_call(table_name, col, primary_key_columns, &row_hlc)
                )
            })
            .collect();
        format!("json_patch('{{}}', json_object({}))", pairs.join(", "))
    };

    let pk_where = if primary_key_columns.is_empty() {
        "rowid = NEW.rowid".to_string()
    } else {
        primary_key_columns
            .iter()
            .map(|pk| format!("\"{pk}\" = NEW.\"{pk}\""))
            .collect::<Vec<_>>()
            .join(" AND ")
    };

    // A row inserted again supersedes its tombstone. Both may carry the
    // same HLC (a delete and an insert in one transaction share it), and a
    // peer lets a tombstone shadow an insert on a tie, so the tombstone
    // must not ship next to the live row. Every column of the new row
    // carries an HLC at least as new as the tombstone's, so the row alone
    // reaches the state here on every peer.
    let retire_tombstone = if table_name == DELETED_ROWS_TABLE {
        String::new()
    } else {
        format!(
            "DELETE FROM {DELETED_ROWS_TABLE}
            WHERE table_name = '{table_name}' AND row_pks = {};",
            row_pks_json_sql(primary_key_columns, "NEW")
        )
    };

    format!(
        "CREATE TRIGGER IF NOT EXISTS \"{trigger_name}\"
            AFTER INSERT ON \"{table_name}\"
            FOR EACH ROW
            WHEN NEW.{HLC_TIMESTAMP_COLUMN} IS NOT NULL
                AND COALESCE((SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = 'triggers_enabled'), '1') = '1'
            BEGIN
            UPDATE \"{table_name}\"
            SET {COLUMN_HLCS_COLUMN} = {json_object},
                {COLUMN_SIGS_COLUMN} = {sigs}
            WHERE {pk_where};

            {retire_tombstone}

            INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified)
            VALUES ('{table_name}', datetime('now'))
            ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified;
            END;"
    )
}

pub(super) fn drop_trigger_sql(trigger_name: &str) -> String {
    format!("DROP TRIGGER IF EXISTS \"{trigger_name}\";")
}

/// Generates the SQL for the AFTER UPDATE CRDT trigger for `table_name`; the
/// one in place while a consumer migration writes, if `migrating` (see
/// [`crate::crdt::migration_clock`]).
pub(super) fn generate_update_trigger_sql(
    trigger_name: &str,
    table_name: &str,
    cols_to_track: &[String],
    primary_key_columns: &[String],
    migrating: bool,
) -> String {
    let pk_where = if primary_key_columns.is_empty() {
        "rowid = NEW.rowid".to_string()
    } else {
        primary_key_columns
            .iter()
            .map(|pk| format!("\"{pk}\" = NEW.\"{pk}\""))
            .collect::<Vec<_>>()
            .join(" AND ")
    };

    // `json_set` on a NULL map returns NULL, which would swallow every
    // column HLC of a row whose map was never initialised (a row written
    // before the HLC existed, or by a raw INSERT that bypassed the insert
    // trigger). Start from an empty map instead.
    //
    // A column is stamped when its value changed, and signed again when it
    // was stamped: by this trigger, or by an `ON CONFLICT DO UPDATE` that
    // set it to its current value and stamped its HLC itself. Both carry
    // the row's HLC. `json_patch` with a NULL (deferred signing) removes
    // the old signature.
    let mut update_statements: Vec<String> = Vec::new();
    if !cols_to_track.is_empty() {
        // A row without column HLCs ships every column under its row HLC.
        // The first entry would hide the others, so spell theirs out first.
        let row_hlcs = row_hlcs_json(cols_to_track, &format!("OLD.\"{HLC_TIMESTAMP_COLUMN}\""));
        update_statements.push(format!(
            "UPDATE \"{table_name}\"
            SET {COLUMN_HLCS_COLUMN} = json_patch({row_hlcs}, COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'))
            WHERE COALESCE(OLD.\"{COLUMN_HLCS_COLUMN}\", '{{}}') = '{{}}'
                AND OLD.\"{HLC_TIMESTAMP_COLUMN}\" IS NOT NULL AND {pk_where};"
        ));
    }
    for col in cols_to_track {
        let changed = value_changed(col);
        let restamped = format!(
            "json_extract(NEW.\"{COLUMN_HLCS_COLUMN}\", '$.{col}') \
             IS NOT json_extract(OLD.\"{COLUMN_HLCS_COLUMN}\", '$.{col}')"
        );
        let row_hlc = format!("NEW.\"{HLC_TIMESTAMP_COLUMN}\"");
        // A consumer migration's result takes the clock right after the one
        // of the value it replaces.
        let (stamp, signed) = if migrating {
            let stamp =
                format!("{MIGRATED_HLC_FUNCTION}(json_extract({COLUMN_HLCS_COLUMN}, '$.{col}'))");
            let signed = format!("CASE WHEN {changed} THEN {stamp} ELSE {row_hlc} END");
            (stamp, signed)
        } else {
            (row_hlc.clone(), row_hlc)
        };
        let sign = sign_call(table_name, col, primary_key_columns, &signed);
        update_statements.push(format!(
            "UPDATE \"{table_name}\"
            SET {COLUMN_HLCS_COLUMN} = CASE WHEN {changed}
                    THEN json_set(COALESCE({COLUMN_HLCS_COLUMN}, '{{}}'), '$.{col}', {stamp})
                    ELSE {COLUMN_HLCS_COLUMN} END,
                {COLUMN_SIGS_COLUMN} = json_patch(COALESCE({COLUMN_SIGS_COLUMN}, '{{}}'), json_object('{col}', {sign}))
            WHERE {pk_where} AND ({changed} OR {restamped});"
        ));
    }
    if migrating && !cols_to_track.is_empty() {
        // The row's clock covers its newest column, and peers past the
        // previous clocks get the migrated values as a resend.
        let row_key = row_pks_json_sql(primary_key_columns, "NEW");
        let changed = cols_to_track
            .iter()
            .map(|col| {
                format!(
                    "SELECT '{table_name}', {row_key}, '{col}', '' WHERE {}",
                    value_changed(col)
                )
            })
            .map(|select| {
                format!(
                    "INSERT INTO {TABLE_RESEND} (table_name, row_pks, column_name, delivered_at)
            {select}
            ON CONFLICT (table_name, row_pks, column_name) DO UPDATE SET delivered_at = '';"
                )
            });
        update_statements.push(format!(
            "UPDATE \"{table_name}\"
            SET {HLC_TIMESTAMP_COLUMN} = {NEWEST_HLC_FUNCTION}({COLUMN_HLCS_COLUMN}, {HLC_TIMESTAMP_COLUMN})
            WHERE {pk_where};"
        ));
        update_statements.extend(changed);
    }
    let all_updates = update_statements.join("\n            ");

    // An `ON CONFLICT DO UPDATE` stamps the column HLCs of every column it
    // assigns, also of one it sets to its current value (see
    // `InsertTransformer::augment_do_update`). That stamp wins LWW here, so
    // it must ship: a changed HLC map marks the table dirty like a changed
    // value does, or the peers keep a value this store has overwritten.
    let any_tracked_changed = if cols_to_track.is_empty() {
        "0".to_string()
    } else {
        cols_to_track
            .iter()
            .map(|col| value_changed(col))
            .chain(std::iter::once(format!(
                "NEW.\"{COLUMN_HLCS_COLUMN}\" IS NOT OLD.\"{COLUMN_HLCS_COLUMN}\""
            )))
            .collect::<Vec<_>>()
            .join(" OR ")
    };

    // D-4: constrain the trigger to only fire when at least one *tracked*
    // column is UPDATE'd. `AFTER UPDATE OF <cols>` is SQLite's built-in
    // column-scoped trigger form; an UPDATE that touches only skipped
    // columns (`_no_sync`-suffixed, structural metadata, or PKs) then does
    // not fire the trigger at all.
    //
    // Empty tracked list is degenerate — the trigger body is inert anyway
    // (the SELECT ... WHERE (0) guard) — so fall back to bare `AFTER UPDATE
    // ON` since `UPDATE OF` with no column list is a syntax error.
    let update_of_clause = if cols_to_track.is_empty() {
        format!("AFTER UPDATE ON \"{table_name}\"")
    } else {
        let column_list = cols_to_track
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!("AFTER UPDATE OF {column_list} ON \"{table_name}\"")
    };

    format!(
        "CREATE TRIGGER IF NOT EXISTS \"{trigger_name}\"
            {update_of_clause}
            FOR EACH ROW
            WHEN NEW.{HLC_TIMESTAMP_COLUMN} IS NOT NULL
                AND COALESCE((SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = 'triggers_enabled'), '1') = '1'
            BEGIN
            {all_updates}

            INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified)
            SELECT '{table_name}', datetime('now')
            WHERE ({any_tracked_changed})
            ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified;
            END;"
    )
}

/// SQL for the map of column HLCs that gives each of `columns` the HLC the
/// expression `row_hlc` yields. Aggregated from rows, because a function
/// call takes a limited number of arguments.
pub(crate) fn row_hlcs_json(columns: &[String], row_hlc: &str) -> String {
    let names = columns
        .iter()
        .map(|column| format!("('{}')", column.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");
    format!("(SELECT json_group_object(column1, {row_hlc}) FROM (VALUES {names}))")
}

/// Whether the update changed what `col` ships. The storage class counts
/// too: SQLite compares `1` and `1.0` as equal, but they are signed and sent
/// as different values.
fn value_changed(col: &str) -> String {
    format!(
        "(NEW.\"{col}\" COLLATE BINARY IS NOT OLD.\"{col}\" \
         OR typeof(NEW.\"{col}\") IS NOT typeof(OLD.\"{col}\"))"
    )
}

/// SQL for the `haex_sign_column` call that signs `col` of the row `NEW`:
/// table, column, the HLC the expression `hlc` yields, the value, then each
/// primary-key name and value. The function builds the canonical row key from
/// them.
fn sign_call(table_name: &str, col: &str, pks: &[String], hlc: &str) -> String {
    let pk_args: String = pks
        .iter()
        .map(|pk| format!(", '{pk}', NEW.\"{pk}\""))
        .collect();
    format!("{SIGN_FUNCTION_NAME}('{table_name}', '{col}', {hlc}, NEW.\"{col}\"{pk_args})")
}

/// SQL for the `row_pks` JSON of the row `row` (`OLD` or `NEW`) names: the
/// same text the delete trigger logs, so a tombstone can be found by it.
///
/// `json_object` refuses a BLOB argument ("JSON cannot hold BLOB values"),
/// so a BLOB key is spelled as the tagged object the scanner emits for it:
/// `{"$blob_hex":"<lowercase hex>"}` (see
/// `crate::db::core::value::BLOB_HEX_TAG`). The nested `json_object` keeps
/// its JSON subtype through the CASE, so it embeds as an object. SQLite
/// spells negative zero without its sign, as the canonical row key does.
fn row_pks_json_sql(pks: &[String], row: &str) -> String {
    let pairs = pks
        .iter()
        .map(|name| {
            format!(
                "'{name}', CASE WHEN typeof({row}.\"{name}\") = 'blob' \
                 THEN json_object('{BLOB_HEX_TAG}', lower(hex({row}.\"{name}\"))) \
                 ELSE {row}.\"{name}\" END"
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("json_object({pairs})")
}

/// Generates the SQL for the BEFORE DELETE CRDT trigger for `table_name`.
///
/// Besides logging the delete, it drops the row's resend entries: a deleted
/// row has nothing to resend.
pub(super) fn generate_delete_trigger_sql(
    trigger_name: &str,
    table_name: &str,
    pks: &[String],
) -> String {
    let row_pks_json = row_pks_json_sql(pks, "OLD");

    format!(
        "CREATE TRIGGER IF NOT EXISTS \"{trigger_name}\"
            BEFORE DELETE ON \"{table_name}\"
            FOR EACH ROW
            WHEN COALESCE((SELECT value FROM {TABLE_CRDT_CONFIGS} WHERE key = 'triggers_enabled'), '1') = '1'
            BEGIN
            INSERT INTO {DELETED_ROWS_TABLE} (id, table_name, row_pks, {HLC_TIMESTAMP_COLUMN}, {COLUMN_HLCS_COLUMN})
            VALUES ({UUID_FUNCTION_NAME}(), '{table_name}', {row_pks_json}, {HLC_FUNCTION_NAME}(), '{{}}');
            DELETE FROM {TABLE_RESEND} WHERE table_name = '{table_name}' AND row_pks = {row_pks_json};
            INSERT INTO {TABLE_CRDT_DIRTY_TABLES} (table_name, last_modified)
            VALUES ('{DELETED_ROWS_TABLE}', datetime('now'))
            ON CONFLICT (table_name) DO UPDATE SET last_modified = excluded.last_modified;
            END;"
    )
}
