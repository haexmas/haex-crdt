CREATE TABLE haex_crdt_origin_progress_no_sync (
    origin TEXT PRIMARY KEY NOT NULL,
    hlc TEXT,
    floor TEXT
);
