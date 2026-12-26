# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.11.2](https://github.com/haexmas/haex-crdt/compare/v0.11.1...v0.11.2) - 2026-12-26

### Fixed

- *(migrations)* ignore temporary tables when reading synced columns

### Other

- *(migrations)* check the synced columns after each schema change
- *(migrations)* read the schema less often while migrating

## [0.11.1](https://github.com/haexmas/haex-crdt/compare/v0.11.0...v0.11.1) - 2026-12-25

### Fixed

- *(migrations)* leave tables no migration changed to the bootstrap hook
- *(migrations)* find what an open left unsigned by a mark of its own
- *(migrations)* sign only what a migration of an open wrote
- *(migrations)* let an old store catch up with several migrations

## [0.11.0](https://github.com/haexmas/haex-crdt/compare/v0.10.0...v0.11.0) - 2026-12-25

### Added

- [**breaking**] keep synced values through schema changes and resends

### Fixed

- *(db)* wait for SQLCipher when another connection initializes it
- *(db)* initialize SQLCipher before databases are opened at once
- *(crdt)* remove the deletes of a table that held a name in between
- *(crdt)* remove the deletes of a dropped table whose name is taken
- *(crdt)* keep deletes of a dropped table off the one that takes its name
- *(crdt)* follow more table rebuilds and check renames before commit
- *(hlc)* reserve migration ticks after a large clock setback
- *(crdt)* keep held values of a column a rebuild adds and copies
- *(crdt)* close gaps in schema changes, resends and held groups
- *(sign)* renew only signatures that were valid with a negative zero

### Other

- file the schema change notes under the 0.11 upgrade ([#143](https://github.com/haexmas/haex-crdt/pull/143))
- *(spaex)* update atoms to 748284c
- move the notes on schema changes to the 0.11 upgrade
- Merge pull request #139 from haexmas/014-column-lifecycle
- Merge pull request #140 from haexmas/chore/update-atoms-8a707d3
- *(spaex)* update atoms to 8a707d3
- *(specs)* record the outcome of the column lifecycle work
- *(specs)* plan column lifecycle and resend semantics
- *(specs)* specify column lifecycle and resend semantics

## [0.10.0](https://github.com/haexmas/haex-crdt/compare/v0.9.1...v0.10.0) - 2026-12-25

### Fixed

- *(migrations)* baseline a column added by a table rebuild
- *(guard)* recognise device-local tables in any letter case
- *(migrations)* follow table renames when a migration changes columns
- *(progress)* keep a later refusal requested across an interrupted pull
- *(schema)* keep a partial row partial when its last clocked column goes
- *(guard)* keep triggers and views of caller SQL from reading the conflict log
- *(migrations)* check a table left without data at the end of a migration
- *(migrations)* replace the only data column of a composite key
- *(scanner)* keep shipping the columns of a row without column clocks
- *(guard)* keep triggers of caller SQL from writing CRDT columns
- *(apply)* resolve unique collisions caused by a merge's writes
- *(apply)* keep device-local values of a row a merge moves
- *(apply)* follow every move of a key within one merge
- *(apply)* skip an incomplete surviving key and follow HLC order
- *(setup)* [**breaking**] refuse unique indexes over generated columns
- *(apply)* report the sent values to the constraint hook
- *(apply)* compare a row without column clocks by its row clock
- *(apply)* match remote table names exactly
- *(schema)* keep queued resends through a column rename
- *(migrations)* keep column records in step with dropped and added columns
- *(write)* stamp by the stored column names
- *(triggers)* stamp and sign a value whose type changes
- *(progress)* keep a refused group requested across interrupted pulls
- *(hold)* keep a held group blocking its scope when its new copy is refused
- *(hold)* keep a held original when its refetched copy is refused
- *(hold)* refuse an unknown signer's group behind a refused one
- *(extract)* [**breaking**] report every table a statement touches
- *(database)* release the connection after a panic in with_connection
- keep every bit of a REAL through JSON
- *(sign)* sign what a failed statement leaves behind
- *(guard)* [**breaking**] keep caller SQL from signing and from bookkeeping tables
- *(apply)* [**breaking**] verify column signatures in the current format only

### Other

- state limits of signing, holding and dropped columns
- *(specs)* mark the tasks of spec 013 as done
- *(progress)* state that a peer adds its own origin to what it served
- align the README and crate docs with the 0.9 releases
- *(lock)* drop the unreachable creation of the parent directory
- *(specs)* define the hardening of sync, signing and guarded SQL

## [0.9.1](https://github.com/haexmas/haex-crdt/compare/v0.9.0...v0.9.1) - 2026-12-23

### Fixed

- *(migrations)* keep compatibility checks within lint limits
- *(migrations)* accept compatible historical digests

### Other

- *(migrations)* state what accepting a historical digest leaves unchanged
- leave the version to the release workflow

## [0.9.0](https://github.com/haexmas/haex-crdt/compare/v0.8.0...v0.9.0) - 2026-12-21

### Fixed

- *(sync)* address review findings in sync resolution
- *(sync)* [**breaking**] reject ambiguous primary keys and unsyncable composite joins
- *(apply)* defer ambiguous merges and preserve displaced unique claims
- *(apply)* preserve references through both original keys during merges
- *(sync)* retain pending cells across partial replays and charge group growth

### Other

- *(apply)* [**breaking**] authorize generated writes through the signer by operation
- *(specs)* map sync integrity checks to regression coverage
- *(specs)* plan sync integrity fixes and regression checks
- *(specs)* define sync integrity regression cases
- *(specs)* mark the keys-and-conflicts polish tasks done
- *(readme)* describe keys, merge indexes and the conflict log as one account

## [0.8.0](https://github.com/haexmas/haex-crdt/compare/v0.7.0...v0.8.0) - 2026-12-19

### Added

- *(apply)* merge rows through the delete log
- *(apply)* merge rows colliding on a merge index
- *(apply)* [**breaking**] add ApplyReport::merged
- *(sync)* store the surviving row key in `haex_deleted_rows.merged_into`

### Fixed

- *(apply)* [**breaking**] address merge review findings
- *(apply)* allow merge delete before survivor cells
- *(apply)* rewrite moved references before row merge
- *(apply)* preserve merge tombstones after survivor delete
- *(apply)* validate merge targets and recompute clears
- *(apply)* retry a merge record after the phase's other writes

### Other

- clarify signatures for merge writes
- *(specs)* mark the delete-log merge tasks done
- *(sync)* re-create contacts under a merged key
- *(specs)* name the survivor in a merge's delete
- *(specs)* merge through the delete log instead of a merge record
- *(sync)* model contacts that merge on an email index
- describe merging on merge indexes

### Added

- *(apply)* [**breaking**] accept composite and foreign-key primary keys, merge `_merge` collisions, and record displaced nullable unique values as conflicts

## [0.7.0](https://github.com/haexmas/haex-crdt/compare/v0.6.8...v0.7.0) - 2026-12-19

### Added

- *(apply)* [**breaking**] report the conflicts an apply opens
- *(database)* [**breaking**] read and resolve conflicts by the tables named
- *(apply)* record the values a unique clear displaces as a conflict
- *(sync)* add the haex_conflicts crate table
- *(setup)* [**breaking**] refuse UNIQUE indexes no rule can resolve
- *(setup)* [**breaking**] accept primary keys of several columns and foreign-key key columns

### Fixed

- *(sync)* restamp conflicts with later clears
- *(sync)* preserve conflict delivery grouping
- *(sync)* preserve displaced conflict snapshots
- *(guard)* deny guarded reads of the conflict log
- *(review)* address setup and sync design findings
- *(setup)* check UNIQUE indexes in the write that creates them

### Other

- *(sync)* scope clear matching per replica
- *(sync)* distinguish clears from null writes
- *(sync)* match full-scan and resend groups
- *(sync)* assert conflict pair delivery
- *(readme)* describe the conflict log and its guard rule
- *(sync)* check that no value a unique clear displaces is lost
- *(readme)* describe composite keys and the unique index rule
- *(sync)* add a join table keyed by two foreign keys to the sync model
- *(apply)* draw the store's own writes during apply out of the UNIQUE clear
- *(apply)* read UNIQUE indexes in one place for setup and apply
- *(setup)* move the key rules into their own module
- *(specs)* close analysis findings on merges and conflicts
- *(specs)* break natural keys, merge indexes and conflicts into tasks
- *(specs)* plan natural keys, merge indexes and a conflict table
- *(specs)* specify natural keys, merge indexes and a conflict table

## [0.6.8](https://github.com/haexmas/haex-crdt/compare/v0.6.7...v0.6.8) - 2026-12-17

### Fixed

- *(read)* allow the data_version pragma FTS5 runs on every read

## [0.6.7](https://github.com/haexmas/haex-crdt/compare/v0.6.6...v0.6.7) - 2026-12-15

### Added

- sign again the values a provider rejects

### Fixed

- *(sync)* preserve unrelated state when resigning rejected values

### Other

- Merge pull request #121 from haexmas/010-resign-unverified
- *(specs)* mark the merged commit and PR tasks of 003, 006 and 008 done
- Merge pull request #118 from haexmas/chore/update-spaex-atoms
- *(spaex)* update atoms to bce961c

## [0.6.6](https://github.com/haexmas/haex-crdt/compare/v0.6.5...v0.6.6) - 2026-12-15

### Fixed

- *(sync)* sign on the calling thread when no thread can be started
- *(sync)* bound the statement text a transaction keeps for reuse
- *(sync)* report the columns of a cached query after it ran

### Other

- *(specs)* bound the reuse guarantees and record the Ed25519 cost
- *(specs)* record the final cost of spec 009 against its success criteria
- describe the parallel batch signing and the reuse of statements
- *(sync)* store the signatures of a commit with less work per row
- *(sync)* sign the columns of a large commit on several threads
- *(sync)* prepare a repeated statement once per transaction
- *(specs)* break the write-statement cost down into tasks
- *(specs)* plan the reuse of statements and the parallel signing of a commit
- *(specs)* specify the cost of write statements and of signing a commit
- *(spaex)* bump atoms to bfac86c
- *(spaex)* drop local review files the atoms now deliver
- *(spaex)* bump atoms to e1ca28b
- *(spaex)* bump atoms to 5bafde4

## [0.6.5](https://github.com/haexmas/haex-crdt/compare/v0.6.4...v0.6.5) - 2026-12-12

### Fixed

- *(review-state)* harden ledger and review workflow
- *(review-state)* preserve findings across review rounds

### Other

- *(spaex)* bump atoms to ef68e4f
- *(spaex)* bump atoms to 6454b29 and adopt the review atoms

## [0.6.4](https://github.com/haexmas/haex-crdt/compare/v0.6.3...v0.6.4) - 2026-12-11

### Fixed

- *(sync)* read served progress and floors together
- *(sync)* keep served progress below a floor too
- *(sync)* serve progress only up to what is not held

### Other

- *(sync)* qualify served progress equality by floors in spec 008
- *(specs)* break the served progress into tasks
- *(specs)* plan the served progress
- *(specs)* specify a served progress that stays below held groups

## [0.6.3](https://github.com/haexmas/haex-crdt/compare/v0.6.2...v0.6.3) - 2026-12-10

### Fixed

- *(sync)* refuse an unreadable statement after a column rename in a migration
- *(sync)* refuse renames a migration could not carry along
- *(sync)* follow each column rename at once and decide on stored names
- *(sync)* carry a renamed column's HLCs and signatures to its new name

### Other

- *(spec)* break renamed-column records into tasks
- *(spec)* plan carrying renamed columns' records
- *(spec)* carry a renamed column's values to its new name

## [0.6.2](https://github.com/haexmas/haex-crdt/compare/v0.6.1...v0.6.2) - 2026-12-10

### Fixed

- *(sync)* undo a failed statement's stamps without copying the pending state

### Other

- *(spec)* break the statement journal into tasks
- *(spec)* plan the statement journal for pending signatures
- *(spec)* specify linear statement cost in large write transactions

## [0.6.1](https://github.com/haexmas/haex-crdt/compare/v0.6.0...v0.6.1) - 2026-12-09

### Added

- *(sync)* derive a row id from its natural key

### Fixed

- *(sync)* ship former key columns of a rebuilt table and move their resend stamp
- *(sync)* sign again the values of a table a migration rebuilt

### Other

- Merge pull request #103 from haexmas/docs/spec-003-release-0.6
- *(specs)* mark the full check of derived ids done
- *(specs)* record the re-signing of rebuilt tables and mark the tasks done
- *(specs)* plan derived row keys and break them into tasks
- *(specs)* specify derived row keys
- *(specs)* call the upgrade fixture a simulated 0.5 store
- *(specs)* record that signed changes shipped as 0.6.0

## [0.6.0](https://github.com/haexmas/haex-crdt/compare/v0.5.0...v0.6.0) - 2026-12-09

### Added

- *(sync)* [**breaking**] key every synced table by one id column
- *(apply)* [**breaking**] resolve concurrent UNIQUE claims by LWW
- *(sync)* [**breaking**] sign every value of an existing store once, on the first open
- *(sync)* [**breaking**] resend a row kept against an older delete instead of restamping it
- *(sync)* [**breaking**] deliver changes under a delivery stamp and queue resends
- *(sync)* [**breaking**] sign every local write and refuse only groups that do not verify
- *(signature)* [**breaking**] answer a signature check with a verdict
- *(hold)* import held groups and progress from a consumer
- *(hold)* refuse groups beyond a scope's hold limit
- *(hold)* scopes queue behind a held group and can be discarded
- *(apply)* [**breaking**] hold transaction groups that cannot be applied yet
- *(progress)* keep the newest HLC received from each origin
- *(hold)* store held transaction groups
- *(apply)* [**breaking**] hold types, options and the Hold constraint decision
- *(migrations)* tables for held changes and per-origin progress
- *(hlc)* the HLC right before another of the same node

### Fixed

- *(sync)* check primary keys on every open and refuse INTEGER PRIMARY KEY DESC without NOT NULL
- *(sync)* spell a batch's row keys in the table's column order
- *(sync)* drop the NULL key handling from the batched upgrade
- *(sync)* sign a table in batches during the upgrade pass
- *(cleanup)* measure the retention window in NTP64 units
- *(review)* address PR 95 findings
- *(apply)* address unique LWW review findings
- *(apply)* handle unique index collation and composite clears
- *(apply)* fan out an absent row's delete after the last phase
- *(apply)* keep a delete of an absent row after the updates
- *(apply)* update the shared resend delivery stamp
- *(apply)* match aliased delete targets before updates
- *(apply)* stop an origin's later groups below a second-pass refusal
- *(apply)* compare delete targets as the table stores their rows
- *(apply)* run a group a row's constraint holds again after the rest
- *(apply)* fan out a batch's deletes before updates to other rows
- *(sync)* move the clock past the delivery stamp of every resend taken in
- *(sync)* resend a row kept against a newer delete again
- *(sync)* find a renamed table by the triggers it carried along
- *(sync)* sign the values of a table a migration renamed on open
- *(sync)* address CI regressions from review fixes
- *(sync)* align review regressions and migration fixtures
- *(sync)* address signed changes review findings
- *(sync)* drop the signatures of restamped columns instead of re-signing
- *(sync)* stamp nothing when a replayed delete leaves no column to restamp
- *(migrations)* refresh CRDT triggers for new columns
- *(sync)* preserve columns already newer than deletes
- *(sync)* preserve late writes during resurrection
- *(hold)* integrate held changes on updated main
- *(hold)* address review findings
- *(sync)* make restamp context explicit
- *(sync)* address review findings
- *(scanner)* ship a column only under its own HLC
- *(apply)* ship the whole row a delete loses to
- *(apply)* decide a delete conflict on the HLCs a row ships
- *(trigger)* ship a column an upsert stamps without changing it
- *(migrations)* avoid duplicate foreign key counts
- *(migrations)* distinguish foreign keys by column mapping
- *(migrations)* tell foreign keys apart by their columns
- *(migrations)* distinguish foreign key constraints
- *(migrations)* fail the foreign key check only on rows the change orphans

### Other

- *(sync)* drop the composite-key upgrade case that the key rules now refuse
- *(migrations)* clarify resend fixture age
- describe the upgrade to 0.6 as one release
- Merge pull request #99 from haexmas/test/issue-48-verification
- *(migrations)* a default a migration adds must not beat a peer edit
- *(apply)* cover equal unique claims
- *(specs)* mark the deep run of the signed UNIQUE clear done
- *(sync)* keep the seed of a claim on a row a later delete frees
- *(specs)* sign UNIQUE clears after spec 003
- *(specs)* mark the UNIQUE LWW tasks done
- describe how concurrent UNIQUE claims resolve
- *(specs)* break LWW for UNIQUE claims into tasks
- *(specs)* stamp UNIQUE clears like restamped columns, unsigned
- *(specs)* plan LWW for concurrent UNIQUE claims
- *(specs)* specify LWW for concurrent UNIQUE claims
- *(sync)* clarify replayed delete resend handling
- ignore Python bytecode from the code checks
- *(sign)* run the cost measurements one at a time
- *(sync)* state what a refusal index and an unsigned column mean
- *(sync)* check that a new store resends nothing its migrations seeded
- *(database)* say when migration rows are signed in their triggers
- *(sync)* cover the fixes for resend, held groups and guarded signing
- *(sign)* look for dropped tables only after a statement that drops one
- *(sync)* assert upgraded values include signed resends
- merge current main into signed changes
- *(sync)* retry held groups during settlement
- *(sync)* model composite BLOB keys, empty BLOBs and the crate's hold
- *(specs)* mark the polish tasks of signed changes done
- describe signed changes, resend and the upgrade to 0.7
- *(sign)* keep pending columns per row and sign a transaction in one call
- *(sign)* time a bulk write with signing on against signing off
- *(sync)* check that converged stores hold only signed values from real writes
- *(signature)* [**breaking**] state the provider contract and keep the no-op provider out of builds
- *(sign)* draw the column signature map out of the install backfill
- *(scanner)* move pagination into its own module
- *(scanner)* draw the canonical row key out of the emitter
- *(sign)* measure a bulk local write before signing
- Merge remote-tracking branch 'origin/main' into 003-signed-changes
- *(specs)* break signed changes into tasks
- *(specs)* plan signed changes
- *(specs)* specify signed changes
- *(specs)* mark the held-changes tasks done
- *(apply)* keep the cost of holding within 3% when everything applies
- held changes, per-origin progress and upgrading to 0.6
- *(hold)* delivery in any order and batch cut converges
- *(hold)* a group marked for a fresh copy is requested and replaced
- *(specs)* mark T002 to T004 done
- *(scanner)* measure a group's size in one place
- *(specs)* mark T001 done
- *(apply)* measure the cost of an apply call
- *(specs)* break held changes into tasks
- *(specs)* plan held changes
- *(specs)* explain why a group can arrive before its row is complete
- *(specs)* specify held changes
- name a row split across batches as a NOT NULL skip
- *(sync)* check convergence of random sync scenarios against a model
- *(spaex)* bump atoms to 895137d and adopt the haex-crdt molecule
- *(database)* cover the failure paths of open
- *(specs)* record the switch to trusted publishing
- *(readme)* trusted publishing and the semver check
- publish through crates.io trusted publishing

## [0.5.0](https://github.com/haexmas/haex-crdt/releases/tag/v0.5.0) - 2026-12-07

### Added

- *(apply)* [**breaking**] let the policy skip constraint violations of UPDATEs too
- [**breaking**] configurable limit for one value or row
- guarded SQL execution and schema changes for untrusted callers
- report the tables of each committed transaction to an observer
- *(database)* multi-statement CRDT write transactions
- *(database)* [**breaking**] DatabaseBootstrap replaces DeviceIdProvider
- *(columns)* [**breaking**] extend the _no_sync suffix from tables to columns
- *(scanner)* make paginate_changes generic over a Paginable trait
- *(scanner)* [**breaking**] add column_eq_filter to scan_table_for_local_changes
- *(cleanup)* expose compute_cutoff pub
- *(insert-transformer)* handle ON CONFLICT DO UPDATE with HLC injection
- *(trigger)* [**breaking**] skip any haex_-prefixed column from trigger tracking
- *(trigger)* [**breaking**] expose additional_skip_columns on TriggerInstallerConfig
- *(hlc)* add new_for_testing shim behind test-shims feature
- *(hlc)* [**breaking**] rename HlcError::DeviceIdProvider back to DeviceStore
- *(db)* add fs2 vault lock to Database::open
- *(store)* add public Store facade with open lifecycle + install_crdt backfill
- *(crdt)* port apply pipeline with all-or-nothing signature contract
- *(db)* port migrations engine with two-journal separation
- *(crdt)* port scanner module trimmed to CRDT-generic surface
- *(crdt)* port cleanup module trimmed to CRDT-generic surface
- *(db)* port execute + execute_with_crdt shell with PostWriteSigner hook
- *(db)* port database read-only shell trimmed to CRDT-generic surface
- *(trigger)* port trigger installer trimmed to CRDT-generic surface

### Fixed

- correct release workflow review findings
- *(trigger)* [**breaking**] let a row inserted again retire its tombstone
- [**breaking**] review findings in CRDT write, apply and migration paths
- *(trigger)* [**breaking**] let a row inserted again retire its tombstone
- *(apply)* [**breaking**] retry a UNIQUE conflict that a later row of the batch resolves
- *(stamp)* stamp the delete log before the rows it may precede
- *(install)* record a table under the name it was created with
- *(migrations)* keep the migration transaction open and refuse REPLACE tables behind comments
- *(transformer)* read ON CONFLICT REPLACE from tokens, not raw text
- *(cleanup)* count every CRDT table in get_crdt_stats
- *(cleanup)* break a time tie by node id when picking max_pruned_hlc
- *(apply)* [**breaking**] count each structural skip under its own reason
- *(hlc)* log deletes made before the HLC is initialized
- *(migrations)* [**breaking**] run each migration with foreign keys off and check them
- *(hlc)* [**breaking**] report a stored HLC beyond the drift tolerance as a clock problem
- *(preflight)* refuse an HLC whose parts are not plain digits
- *(apply)* [**breaking**] treat a null primary-key value as an invalid row identity
- *(trigger)* recreate triggers on reinstall and restore any missing one
- *(write)* refuse connection pragmas and key rewrites through DO UPDATE or rowid
- *(apply)* skip rows and values a peer produces legitimately instead of wedging sync
- *(scanner)* keep tolerating a policy-owned signature encoding
- *(guard)* protect the crate's triggers and bookkeeping tables from callers
- *(database)* keep triggers in step with schema changes in every write
- refuse synced tables whose key conflicts replace rows
- *(database)* stamp rows that apply_migrations seeds, as open does
- *(error)* write the connection, PRAGMA and I/O error messages in English
- *(value)* reject REAL and TEXT values JSON cannot carry unchanged
- *(insert-transformer)* match CRDT metadata columns case-insensitively in DO UPDATE SET
- propagate SQL errors that were replaced by default values
- fail on corrupt column HLC and signature maps instead of reading them as empty
- *(migrations)* fail a CREATE TABLE the CRDT transform cannot parse
- *(transformer)* refuse UPDATE OR REPLACE on synced tables
- order HLCs numerically at any width, in Rust and SQL (P2-1) ([#63](https://github.com/haexmas/haex-crdt/pull/63))
- *(write)* refuse UPDATEs of primary-key columns on synced tables
- *(transformer)* refuse INSERT OR REPLACE on synced tables
- *(write)* refuse transaction-control statements inside a write
- *(trigger)* compare tracked columns binary so NOCASE edits are stamped
- neue Spalte bekommt Baseline-Spalten-HLC auf bestehenden Zeilen
- *(transformer)* keep the row HLC on UPDATEs confined to _no_sync columns
- *(apply)* persist the remote HLC so a restart cannot reissue it
- *(database)* install triggers on tables a later migration creates
- *(apply)* preserve newer row updates across deletes
- *(apply)* apply the delete-log before other tables in a batch
- *(install)* refuse _no_sync tables in install_crdt
- *(review)* type oversized remote apply errors
- close guarded-write gaps found in review
- observe changes in without-rowid tables
- *(sync)* stamp explicitly opted-in no-sync tables
- *(sync)* accept legacy BLOB signatures
- *(sync)* stamp rows written before the HLC existed
- *(sync)* [**breaking**] keep BLOB values and keys typed across sync
- *(error)* pass database errors through typed
- *(database)* harden read callbacks and panic cleanup
- reapply local Spec Kit skill patches the CLI refresh dropped
- refresh Spec Kit bootstrap and bundled workflow with current specify-cli
- *(database)* erase SqlCipherKey's buffer on drop
- *(trigger)* drop `INSERT OR REPLACE` on dirty_tables (issue #28)
- *(apply)* classify PRIMARY KEY INSERT failures as recoverable
- *(apply)* honor policy admission and successful write boundaries
- *(tests)* use internal with_locked_conn and apply fmt
- *(database)* revert a stray doc-comment line leaked from feat/bootstrap-hook
- *(database)* use one provider UUID per open
- *(migrations)* preserve upgrades from the released v0.1 bootstrap
- *(apply)* reject malformed full remote HLCs
- *(apply)* [**breaking**] refuse an over-drift batch before the transaction opens
- *(hlc)* [**breaking**] give every HLC one 12h remote-drift tolerance
- *(apply)* advance the clock past accepted HLCs, not received ones
- *(hlc)* [**breaking**] report a remote-clock drift refusal as drift
- *(apply)* [**breaking**] refuse reserved and _no_sync columns from remote changes
- *(scanner)* ship _no_trigger columns again; that suffix gates triggers, not sync
- *(scanner)* gate the filter identifier at the function boundary
- *(scanner)* reject identifier-unsafe column_eq filter names
- *(scanner)* honour the _no_trigger suffix rule when emitting changes
- address PR 15 review findings
- address PR 14 review findings
- *(db)* address vault lock review findings
- address PR 11 review findings
- *(store)* address PR 10 review findings
- *(crdt)* address follow-up PR 9 review
- *(crdt)* address PR 9 apply review findings
- *(db)* serialize concurrent migration application
- *(crdt)* address scanner review findings
- *(crdt)* address cleanup review findings
- *(db)* address CodeRabbit write-path review
- address C1 review findings
- address trigger review findings
- *(transformer)* reject CTAS rewrites
- *(transformer)* reject unsafe inserts and preserve DDL

### Other

- *(specs)* mark the crates.io PR task done
- *(specs)* land the crates.io revision in its own PR
- *(specs)* record the feat bump check and the checkout pin
- *(readme)* crates.io dependency and links that work on crates.io
- package only the crate files for crates.io
- publish releases to crates.io
- *(specs)* publish releases to crates.io
- *(specs)* mark the release PR task done
- *(specs)* mark the release workflow tasks done
- *(readme)* document releases and pin v0.5.0
- set the version to 0.5.0 for the first release
- add the release-plz release workflow
- *(specs)* use the App client ID that create-github-app-token v3 expects
- *(specs)* break the release workflow into tasks
- *(specs)* plan the release workflow
- *(specs)* specify the release workflow
- *(spaex)* bump atoms to 8a575d7
- *(spaex)* bump atoms to 7ea17d5 and install Spec Kit for claude and codex
- *(speckit)* add generated Codex agent files
- *(speckit)* add the codex files the setup left uncommitted
- *(trigger)* move the trigger SQL into its own module
- tighten the added-column and legacy-migration regression tests
- *(spaex)* bump atoms to 2b006b9
- build the docs with warnings as errors
- fix the broken intra-doc links
- *(tests)* split the last test files over 500 lines
- *(claude)* turn off commit and PR attribution trailers
- split the two production files over 500 lines
- remove stale porting notes and correct the in-memory path claim
- *(lock)* drop the lock_path field kept alive only for a linter
- enforce code checks in pull requests
- *(spaex)* adopt code-checks and plan-reuse atoms
- *(spaex)* bump atoms to e7aa6a7
- *(spaex)* bump atoms to a058b6d
- *(spaex)* migrate decisions to schema 2
- *(hlc)* [**breaking**] expose the HLC origin as a Uuid instead of a raw u128 node
- move inline test modules into separate files
- *(readme)* mark v0.4.0 as unreleased
- *(readme)* name the Cargo.toml version 0.4.0
- document that primary-key-only synced tables ship nothing
- *(database)* make no-sync delete tests deterministic
- run every test target of the package
- *(spaex)* record cargo test overlap decision
- *(coderabbit)* review spaex changes
- *(spaex)* preserve constitution decisions
- *(spaex)* bump atoms to f2be88b and rebuild the constitution
- *(spaex)* bump atoms to f2be88b and rebuild the constitution
- *(spaex)* exclude unrelated devshell changes
- *(spaex)* bump atoms to a6e6a0a
- *(spaex)* bump atoms to d70bb8f
- clarify legacy haex-vault references
- name the app haex-vault, the predecessor haex-vault 2.x
- *(spaex)* bump atoms to d7af7c8
- *(spaex)* stop tracking install.lock
- *(spaex)* bump atoms to 3984c27
- *(spaex)* adopt remaining haexmas/atoms molecules at 1e201c4
- describe guarded writes, reads and schema mode
- Merge pull request #38 from haexmas/fix/stamp-bootstrap-rows
- [**breaking**] remove the haex-vault DbConnection layer
- *(database)* document transaction byte accounting and query-only guard behavior
- bump atoms revision for speckit CLI 1.0.11 pin
- Merge pull request #30 from haexmas/fix/sqlcipherkey-zeroize
- re-adopt spaex on the current manifest layout
- *(trigger)* verify dirty timestamp refresh
- *(device-id)* correct _no_trigger typo to _no_sync in DatabaseBootstrap docstring
- *(apply)* cover primary key skip and abort guarantees
- Merge pull request #25 from haexmas/feat/apply-policy
- Document bootstrap method and test database helper
- *(apply)* cover the ApplyPolicy hooks directly
- *(apply)* satisfy clippy and rustfmt on the new ApplyPolicy code
- *(apply)* update end-to-end acceptance test for ApplyOutcome
- *(apply)* [**breaking**] widen apply_remote_changes with a transaction-aware ApplyPolicy
- retry Rustup toolchain downloads
- *(database)* [**breaking**] remove reconcile_device_id, provider is authoritative
- *(migrations)* cover crate-journal drift and a legacy/current column clash
- *(crdt)* [**breaking**] collapse the column suffix rules to _no_sync only
- *(apply)* make the pre-transaction phase one named thing
- Document HLC folding when applying remote row changes
- *(scanner)* make ScanFilters Copy and finish the budget caveats
- *(scanner)* keep the ScanFilters doc space-agnostic
- *(scanner)* rename Paginable::hlc_timestamp to transaction_hlc
- *(scanner)* [**breaking**] collapse the scan filters into ScanFilters
- repin graphify-first-authoring to atoms 1.0.2 (97d2260)
- adopt spaex + graphify-first-authoring molecule
- *(columns)* [**breaking**] suffix CRDT metadata columns with _no_trigger — single skip rule
- *(trigger)* swap haex_ prefix rule for _no_trigger suffix (design D-4 revised)
- Revert "feat(trigger)!: expose additional_skip_columns on TriggerInstallerConfig"
- *(table-names)* [**breaking**] apply _no_sync suffix uniformly to CRDT bookkeeping tables
- *(v0.1.0)* dual-license MIT OR Apache-2.0, add CI, tag release
- assert synchronized HLC preservation
- *(acceptance)* add plan §8 end-to-end two-device sync test
- *(store)* rename Store facade to Database
- *(db)* rename PostWriteSigner -> PostWriteHook
- cover trigger API documentation
- drop tombstone terminology; add tests for previously-untested modules
- Initial extraction skeleton with Batch A ported from haex-vault
