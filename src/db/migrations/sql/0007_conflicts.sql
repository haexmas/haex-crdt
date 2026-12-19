CREATE TABLE haex_conflicts (
    table_name TEXT NOT NULL,
    index_name TEXT NOT NULL,
    loser_pks TEXT NOT NULL,
    claim_hlc TEXT NOT NULL,
    claim_digest TEXT NOT NULL,
    winner_pks TEXT NOT NULL,
    displaced TEXT NOT NULL,
    resolved TEXT,
    haex_hlc_no_sync TEXT,
    haex_column_hlcs_no_sync TEXT NOT NULL DEFAULT '{}',
    haex_column_sigs_no_sync TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (table_name, index_name, loser_pks, claim_hlc, claim_digest)
);
