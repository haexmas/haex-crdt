CREATE TABLE haex_crdt_resend_no_sync (
    table_name TEXT NOT NULL,
    row_pks TEXT NOT NULL,
    column_name TEXT NOT NULL,
    delivered_at TEXT NOT NULL,
    PRIMARY KEY (table_name, row_pks, column_name)
);
--> statement-breakpoint
CREATE INDEX haex_crdt_resend_delivered_idx_no_sync
    ON haex_crdt_resend_no_sync (table_name, delivered_at);
