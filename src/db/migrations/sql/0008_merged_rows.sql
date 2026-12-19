CREATE TABLE haex_merged_rows (
    table_name TEXT NOT NULL,
    merged_pks TEXT NOT NULL,
    survivor_pks TEXT NOT NULL,
    haex_hlc_no_sync TEXT,
    haex_column_hlcs_no_sync TEXT NOT NULL DEFAULT '{}',
    haex_column_sigs_no_sync TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (table_name, merged_pks)
);
