CREATE TABLE haex_crdt_dropped_columns_no_sync (
    table_name TEXT NOT NULL,
    column_name TEXT NOT NULL,
    PRIMARY KEY (table_name, column_name)
);
