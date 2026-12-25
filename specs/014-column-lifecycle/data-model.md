# Data model

`haex_crdt_dropped_columns_no_sync (table_name, column_name)`, both the key: columns this store
dropped and has not added again. An entry follows a table rename and goes when the column exists
again or its table is gone.

`haex_crdt_resend_no_sync.delivered_at` may be empty inside a transaction, or after an interrupted
open: queued, stamp still to be assigned.

`haex_crdt_configs_no_sync` holds two new keys: `consumer_migration` while one writes, never
committed, and `negative_zero_signatures`, set to `complete` once the upgrade pass is through.
