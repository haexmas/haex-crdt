CREATE TABLE haex_crdt_held_groups_no_sync (
    id INTEGER PRIMARY KEY,
    origin TEXT NOT NULL,
    hlc TEXT NOT NULL,
    scope TEXT,
    reason TEXT NOT NULL,
    detail TEXT,
    refetch INTEGER NOT NULL DEFAULT 0,
    received INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL,
    changes BLOB NOT NULL,
    held_at INTEGER NOT NULL,
    UNIQUE (origin, hlc)
);
--> statement-breakpoint
CREATE INDEX haex_crdt_held_groups_scope_index ON haex_crdt_held_groups_no_sync (scope, hlc);
--> statement-breakpoint
CREATE TABLE haex_crdt_held_rows_no_sync (
    group_id INTEGER NOT NULL,
    table_name TEXT NOT NULL,
    row_pks TEXT NOT NULL,
    PRIMARY KEY (group_id, table_name, row_pks)
);
--> statement-breakpoint
CREATE INDEX haex_crdt_held_rows_row_index ON haex_crdt_held_rows_no_sync (table_name, row_pks);
