# haex-crdt

SQLite + SQLCipher storage with column-level LWW CRDT sync (uhlc-based Hybrid Logical Clocks). Extracted from haex-vault 2.x (Legacy); consumed by `haex-vault` 3.x, which supersedes it.

The current release line is **0.9**. Install it from [crates.io](https://crates.io/crates/haex-crdt) or use the [release tag](#releases). See the [changelog](CHANGELOG.md) for breaking changes. Dual-licensed **MIT OR Apache-2.0**.

**Ownership**: source lived in haex-vault 2.x (Legacy). This repository is the extraction target; `haex-vault` 3.x depends on it. The surface only haex-vault 2.x needed (the JSON `DbConnection` layer with `execute` / `execute_with_crdt` / `select` / `select_with_crdt`, `PostWriteHook`, the `test-shims` feature) has been removed; the write path is `Database::write`, the read path `Database::read`.

## Releases

**Depending on a release.** Every release `X.Y.Z` is published on [crates.io](https://crates.io/crates/haex-crdt) and tagged `vX.Y.Z` in this repository. Depend on it from crates.io:

```toml
haex-crdt = "0.9"
```

or by tag, not by commit:

```toml
haex-crdt = { git = "https://github.com/haexmas/haex-crdt", tag = "v0.9.1" }
```

Tags are never moved, deleted or reused; a published version is never replaced, only yanked.

**Versions.** Versions follow semantic versioning and are derived from the Conventional Commits on `main`. Below 1.0, a breaking change (`!` or a `BREAKING CHANGE:` footer) raises the minor version (`0.5.0` → `0.6.0`); any other `feat`, `fix`, `perf` or `refactor` raises the patch version (`0.5.0` → `0.5.1`). [`CHANGELOG.md`](CHANGELOG.md) has one entry per release and marks every breaking change `[**breaking**]`; to upgrade, read the entries between your current version and the new one.

**Cutting a release.** The [release workflow](.github/workflows/release.yml) runs [release-plz](https://release-plz.dev) on every push to `main` and keeps one pull request `chore: release vX.Y.Z` current with the next version and its changelog entry. Only `feat`, `fix`, `perf` and `refactor` commits open it; other commits are listed once it is open. To release, review that pull request, wait for CI and merge it with rebase-merge or a merge commit, never squash; the version is published on crates.io, then the tag and the GitHub release follow. Do not edit the version in `Cargo.toml`, create `v*` tags or run `cargo publish` by hand. The workflow acts as a GitHub App whose credentials are the repository secrets `RELEASE_PLZ_APP_CLIENT_ID` and `RELEASE_PLZ_APP_PRIVATE_KEY`, so that CI runs on the release pull request. It publishes through crates.io trusted publishing, without a registry secret. The release pull request also reports the result of [cargo-semver-checks](https://github.com/obi1kenobi/cargo-semver-checks) against the last published version; an API break that no commit declares still raises the minor version.

## Upgrading from 0.10

0.11 changes the following. Check these before rolling it out.

- **Apply outcome.** `ApplyReport` has the field `skipped_dropped_column`, and `refused` also counts cells of an unknown signer left out beside a held group (`RefusalReason::UnknownSigner`).
- **Dropped columns, updates in migrations and renamed tables** behave as described under [Writing and reading](#writing-and-reading).
- **Negative zero** is signed and shipped as zero. The first open renews signatures over the other form once.

## Upgrading from 0.9

0.10 changes the following. Check these before rolling it out.

- **Old BLOB signatures.** Changes signed in the untyped BLOB format of versions before 0.5.0 are refused.
- **Generated columns.** Setup refuses a `UNIQUE` index over a generated column, with the reason it gives for an index on an expression.
- **Table names.** Remote changes for a table name in another letter case are held for a missing table.
- **Guarded SQL** may not use names starting with `z_dirty_` for common table expressions or aliases, create objects on or named like the crate's own tables, or create triggers that write them.
- **Table-name helpers.** `extract_table_names_from_*` report the tables of subqueries, joins and expressions and leave out common table expressions. The primary table stays first.
- **Constraint hook.** `ApplyPolicy::on_constraint` receives the values as the peer sent them.

## Upgrading from 0.8

Before rolling out the new version, check the following schema rules on every replica. Setup checks existing synced tables on open, including those whose triggers are current.

- **Primary keys require BINARY collation** on both the column and the primary index. SQLite can treat `A` and `a` as one key under `NOCASE`, while signatures and tombstones distinguish them. Setup reports `PrimaryKeyCollation` for incompatible keys. Choose a stable spelling across replicas, reconcile existing records and foreign keys, and migrate to a binary key. Keep case-insensitive lookup on a separate data column. Changing a key's spelling requires reconciling its signed history too.
- **Composite keys need a synced data column.** Setup reports `MissingMembershipColumn` when only key and `_no_sync` columns exist. Add a tracked value before upgrading. For an existing join, add `present INTEGER NOT NULL DEFAULT 1` and explicitly write the existing memberships through the sync write path so they receive clocks and signatures. Check the scan before retiring any replica that might have unique memberships.

```sql
CREATE TABLE note_tags (
    note_id TEXT NOT NULL REFERENCES notes(id),
    tag_id TEXT NOT NULL REFERENCES tags(id),
    present INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (note_id, tag_id)
);
```

Reserve `_merge` for stable identities. If a value can move between records, use an ordinary nullable unique index. When a peer first sees a new key claiming an existing merge identity it cannot distinguish a duplicate from reuse of that identity. For two established rows with distinct claim timestamps, the default policy holds the assignment until a release arrives. A genuine unresolved collision can remain held and needs a correction at the source. Deploy this rule to every writer before relying on it. Earlier versions can still emit a destructive merge.

An ordinary repeat of a held delivery now retains previously received cells even when a relay sends only a subset. Explicit `Hold::Refetch` still requests a replacement. A larger pending group must fit the hold budget.

### Custom apply policies

Replace the parameterless `local_signer()` and the merge permission flag with
`ApplyPolicy::local_signer(&self, kind: LocalWriteKind) -> Option<&dyn SignatureProvider>`.
Return a signer for each operation your policy permits. Return `None` to leave a collision
to `on_constraint`. The default implementation declines all three. `SignatureApplyPolicy`
supplies its provider for all three.

| Operation | Writes authorized by supplying a signer |
| --- | --- |
| `LocalWriteKind::UniqueClear` | Clear the admitted row's losing claim and record its conflict. |
| `LocalWriteKind::CrossedClear` | Clear one claim on each of two rows and record both conflicts. |
| `LocalWriteKind::Merge` | Merge identities, rewrite child references and record the losing key's deletion. Also applies to incoming merge deletes. |

A policy that can only modify the admitted row should supply a signer for `UniqueClear` alone.
Keep each decision stable during apply. If the signer is withdrawn before the engine finishes
a pending write, the transaction rolls back.

## Upgrading to 0.6

0.6 changes two things a consumer adapts to: the crate holds remote changes that cannot apply yet, and every change is signed. Coming from 0.5, read both parts.

### Held changes

The crate now handles remote changes that cannot apply yet. A consumer that held, parked or replayed such changes with its own code, or kept its own per-origin sync progress, drops that code:

- **Remove** your own hold, park, replay and progress tables and code. Move what they hold once, in a migration of your own: `Database::import_held(groups)` stores `ImportedGroup`s as held (nothing is applied, progress unchanged, no limits), `Database::import_progress(&vector)` raises the progress vector. Then drop your tables.
- **Pulls**: request from `Database::begin_pull()` and call `Database::finish_pull(&served)` with the vector the peer served once the pull is done. That vector is the peer's `served_progress()` plus its own origin with the newest own change it served, which the crate does not add. `Database::progress()` reads the stored vector.
- **Serving a pull**: report `Database::served_progress()` as what you served, not `progress()`, and send nothing beyond it. It stays below every group the store holds and below a group refused at its scope's limit, neither of which is in its tables, so the peer keeps asking for them. Read it and scan under the same exclusion as your writes (0.6.4).
- **Configuration**: `DatabaseConfig` has two new fields, `hold_limits: HoldLimits` (256 MiB per scope and for unscoped groups by default) and `hold_policy: Arc<dyn HoldPolicy>` (`NoHoldPolicy` holds nothing of its own). A struct literal needs both.
- **Report**: `ApplyReport::skipped_unknown_table` and `skipped_unknown_column` and `SkipReason::MissingTable` and `UnknownColumn` are gone: such a group is held, also its changes to tables that exist. New counters `held`, `released`, `discarded` and `refused` count changes, `unique_cleared` the cells a [`UNIQUE` collision](#writing-and-reading) cleared; `ApplyOutcome::groups` lists the groups behind them. `MigrationReport` gains `retry`, the result of the retry after the migrations; `Database::last_retry()` returns the one after open and schema-mode writes.
- **Constraints**: `ConstraintDecision` gains `Hold`. `SignatureApplyPolicy` answers it instead of `SkipRow`, so a row failing `NOT NULL`, `UNIQUE`, `CHECK` or its primary key holds every group writing that row instead of being skipped. A custom `ApplyPolicy` that wants holds returns `Hold` from `on_constraint`.
- **Free function**: `apply_remote_changes` keeps its signature and holds nothing of a policy's own; `apply_remote_changes_with` takes `HoldOptions` (limits and policy) as well.

### Signed changes

Every change is signed. A store signs each column when it writes it and refuses every remote change without a valid signature; a refused change no longer fails the batch, only its transaction group. A consumer:

- **Provider**: configures a `SignatureProvider` that really signs. `NoopSignatureProvider` exists only with the `test-support` feature, for dev-dependencies. `sign_column` must return non-empty bytes; the crate stores them as lowercase hex and ships them as `ColumnChange::sig`. A provider error fails the write.
- **Batch signing**: the crate signs the columns of a transaction at commit with one call to `sign_columns`. Its default calls `sign_column` for each column, and for `PARALLEL_SIGNING_THRESHOLD` (256) columns or more on a device with several cores it does so from several threads at once, in contiguous parts, keeping the order. A provider that must not be called from several threads at once overrides `sign_columns`.
- **Repeated statements**: within one write transaction, a statement text that comes again is not parsed or rewritten again, and SQLite does not compile it again while the connection's statement cache (64 statements) holds it and no guard was installed in between; its parameters still count against the size limit on every call. The transaction keeps at most 4 MiB of statement text; a text beyond that is prepared on every call. Any statement other than `SELECT`, `INSERT`, `UPDATE` or `DELETE`, and `copy_rows_verbatim`, can change the schema, so it makes the transaction forget what it kept.
- **Verdict**: `verify_column` returns a `Verdict` instead of a `Result`: `Valid` applies, `UnknownSigner` holds the group (`HeldReason::UnknownSigner`), `Invalid` refuses it. A provider that cannot decide answers `Invalid`. A change without a signature is `Invalid` without asking the provider. A custom `ApplyPolicy` implements `verdicts`; its default refuses everything. See [custom apply policies](#custom-apply-policies) for signing changes generated during conflict resolution.
- **Delivery stamp**: `ColumnChange` gains `delivered_at` (`deliveredAt` on the wire, only when set), the HLC under which a store ships a change again. Storage, relay and paging keep it unchanged, it is not signed.
- **Order**: order, page and filter changes by `ColumnChange::delivery_hlc()`, not by `hlc_timestamp`. Progress, groups and holds use it; `hlc_timestamp` still decides which value wins.
- **Refusals**: `RefusalReason::Signature { change }` in `ApplyOutcome::groups.refused` and `ApplyReport::refused_signature` are a security event: a peer sent a change no vault member signed. Progress does not advance for that delivery origin in the same batch. `change` is `None` when a stored group is refused during retry. `Error::SignatureVerificationFailed` and `Error::UnexpectedSignatureUnderNoop` are gone.
- **New signers**: call `Database::retry_held()` when the provider learns a signer, so groups held as `UnknownSigner` apply. A signer revoked meanwhile is `Invalid`, and its groups are refused. The one exception is a held change signed with a negative zero by an earlier version: the first open with this version signs it again as this store.
- **Upgrade pass**: the first open with 0.6 signs every value the store holds under its existing HLC, values from other stores included, signs the held groups, and queues every value for resend. The next scan ships the store's whole content once, so expect that traffic after the update. It signs each table in batches of 500 rows along the primary key, each committed on its own, so it holds one batch in memory and an interrupted pass resumes after the last committed batch on the next open; a provider error fails the open.

## Scope

Provided by this crate:

- Encrypted SQLite storage (SQLCipher).
- A migration engine with two journals — crate-owned CRDT bookkeeping and consumer-owned schema, per [plan §4.3](https://github.com/haex-space/haex-vault/blob/main/docs/plans/2026-09-04-haex-crdt-extraction-plan.md). Each migration runs with foreign keys off and a `PRAGMA foreign_key_check` before its commit, so a table rebuild does not cascade into child tables; the check fails a migration only on rows it leaves without a parent, not on rows that were orphaned before (a sync applies remote changes with foreign keys off); rows a migration inserts or deletes in a synced table sync like any other write.
- HLC service (uhlc-based Hybrid Logical Clocks with SQLite-persisted state).
- Column-level LWW CRDT infrastructure: schema transformer, trigger installer, scanner, apply pipeline.
- Held changes: a remote transaction group that cannot apply yet (a row whose other cells are still on their way, a table or column a migration has not created yet, a constraint another change will release, or a hold of the consumer's [`HoldPolicy`](src/crdt/hold/mod.rs)) is kept whole in the store, not dropped, and retried by the apply calls that can complete it, after every migration and schema-mode write, on open, and by `retry_held`. A cell of an unknown signer does not join a group held from a trusted one: it is left out, named in the outcome (`RefusalReason::UnknownSigner`) and requested again by later pulls, and progress stays below it until then. A group is discarded when every row it writes was deleted, or when a requested fresh copy was not returned by the peer through that group's HLC; a replacement copy held again remains stored. Groups of one hold scope apply in HLC order; each scope has a byte limit (`DatabaseConfig::hold_limits`), and a group beyond it is refused and named in the outcome rather than held. `held_groups` lists them, `discard_held` drops a scope's groups.
- Per-origin progress: the newest HLC received from each origin, raised in the same transaction as what it covers and never up to a group refused since the last `begin_pull()`. A consumer's transport asks a peer from `begin_pull()`, ends the pull with `finish_pull(&served)`, and serves a peer up to `served_progress()`, which stays below every held group and every refused group no completed pull has brought back; moving the transport into the crate is not planned.
- Signed changes: every column is signed by the store that writes it, before its transaction commits, and every remote change without a valid signature is refused per transaction group, so an invalid change blocks nothing else. A change signed by a signer the provider does not know yet is held until it does.
- Resend: a store ships a value it holds again, under its original HLC and signature with a new delivery stamp, when a peer may have dropped it or be past it (a row kept against a delete, a value a migration changed, the one-time signature upgrade). A store that takes in a resent value passes it on under a delivery stamp of its own, once, so it also reaches stores that never meet the first one. Peers cannot request deleted data back; the store that still has it resends it.
- Cleanup / retention utilities for deleted-row logs and resend entries.
- Pluggable [`DatabaseBootstrap`](src/device_id.rs) — consumers supply the UUID for each logical replica. The implementation is authoritative on every open and must return a stable UUID when the same replica reopens the same DB file.
- Pluggable [`SignatureProvider`](src/signature.rs) — consumers supply per-column signing and verification without this crate depending on any identity system. `NoopSignatureProvider` exists only for tests, behind the `test-support` feature.
- Pluggable [`MigrationSource`](src/migration.rs) — consumers control where schema migration SQL comes from.

Not provided (intentionally):

- Sync transport (iroh, WebSocket, cloud). Scanner + apply are transport-neutral; wire them up in your consumer.
- Identity, UCAN, or MLS. `SignatureProvider` is the interface.
- Any Tauri or async framework opinion beyond what `rusqlite` already implies (blocking I/O).

## Writing and reading

`db.write(|tx| { ... })` runs one `IMMEDIATE` transaction on the CRDT write path. Every `tx.execute`, `tx.query_map` and `tx.query_row` goes through the CRDT transformer, so callers never stamp the HLC by hand, and all writes in the closure share one HLC — one transaction group for sync. Tables ending in `_no_sync` pass through untouched. The closure commits on `Ok` and rolls back on `Err` or a panic. Transaction control, pragmas other than the foreign-key and schema-introspection ones, and assigning a primary-key column or a rowid alias (in `UPDATE` or `ON CONFLICT DO UPDATE`) are refused with `UnsupportedStatement`. The serialized parameters of all writes count against `DatabaseConfig::max_transaction_bytes` (default `MAX_CRDT_TRANSACTION_BYTES`); the write that would cross it fails with `TransactionTooLarge` before it runs. `DatabaseConfig::max_value_bytes` (default `MAX_VALUE_BYTES`, SQLite's own default) bounds one string or BLOB value and one row on the connection, also values SQL computes itself (`zeroblob`, `randomblob`, `printf`); a larger one fails with `ValueTooLarge` before it is allocated. It also bounds the rows of `sqlite_master`, so it must leave room for the SQL of every table and trigger.

**A delete against a newer update.** A row deleted on one device and updated later on another stays, on both devices. The device that still holds the row keeps it when a column it ships is newer than the delete, and then queues every column of the row it ships for resend under one new delivery HLC. The next scan ships them again with their own HLCs, values and signatures, so the deleting device gets the whole row back rather than only the changed columns, and the signatures still verify. Applying such a batch therefore leaves local changes to scan and push. An update that sets a column to the value it already holds is not newer: it ships nothing and loses to the delete.

**A row that arrives in parts.** A scan ships each column under the transaction that last wrote it, and `paginate_changes` keeps transactions whole, not rows. A row whose NOT NULL columns were last written in different transactions can therefore arrive across several batches. The store holds a group that cannot create the row yet (`HeldReason::IncompleteRow`, listed in `ApplyOutcome::groups.held`) and applies it once the missing cells arrive; the consumer keeps and replays nothing. Only a custom `ApplyPolicy` that answers such a failure with `ConstraintDecision::SkipRow` gets the change back as `SkipReason::Constraint` in `ApplyOutcome::skipped`. A column that has never been written on a device does not ship from it, so a local write to a row that has not fully arrived does not overwrite the columns still on their way.

**Primary keys.** A synced table is keyed by its primary key, of one column or several, and a key column may be a foreign key, so a join table can be keyed by the two rows it joins. Setting up a table without a primary key fails with `CrdtSetupError::PrimaryKeyMissing`, and one with a key column that admits `NULL` with `CrdtSetupError::PrimaryKeyNullable`: SQLite allows `NULL` in a key column of a table with a rowid unless it is declared `NOT NULL` or is the `INTEGER PRIMARY KEY` that aliases the rowid (not `INTEGER PRIMARY KEY DESC`), but such a key names no single row. The key's values ship as plain values, as the crate ships every value; hiding them from a sync server is the transport's task, not the crate's. Where two stores, unaware of each other, may write rows that clash, the schema says which of three cases applies:

1. **The row's identity is its key.** Two stores that create a row under the same key create the same row, and its cells merge by last-writer-wins like any update. A join keyed by `(note_id, tag_id)` can ship a `present` column. A setting keyed by `(device, name)` can ship a `value` column.
2. **The identity is found later.** Two rows created under different keys may turn out to be one, such as two contacts with the same immutable directory ID. A `UNIQUE` index whose name ends in `_merge` says so, and two rows that collide on it merge into one (*One row found twice* below).
3. **Distinct rows that must not share a value.** A `UNIQUE` index with a nullable column, such as a slug, keeps two rows apart; when both claim one value, the newer claim keeps it, the older one is cleared and recorded as a conflict (*Two rows claiming one unique value* below).

**Unique indexes.** Every `UNIQUE` index of a synced table other than its primary key must be case 2 or 3, or setting up the table fails with `CrdtSetupError::UniqueIndexUnresolvable`, naming the table, the index and a `UniqueIndexReason`. An index named `<name>_merge` merges, whatever its columns. Any other index with a nullable column is cleared. An index whose columns are all `NOT NULL` and whose name does not end in `_merge` is refused (`NotNullWithoutMerge`): move its columns into the primary key, make one of them nullable, or create it as `CREATE UNIQUE INDEX <name>_merge ON ...`. An inline `UNIQUE` on a column or a `UNIQUE (...)` table constraint gets an index SQLite names `sqlite_autoindex_*`, so it can never be a merge index; an inline `UNIQUE NOT NULL` is therefore always refused. A partial index (`Partial`) and an index on an expression (`Expression`) are refused, `_merge` or not: a `NULL` cannot be relied on to end a collision there. The rules run whenever a table's triggers are set up, in the write that creates a `UNIQUE` index, and, for every synced table, on every open after the migrations, so a store whose schema breaks them does not open until a migration fixes it.

**Two rows claiming one unique value.** Two devices that, unaware of each other, give two different rows the same value in a `UNIQUE` index that is not a merge index end with the newer claim: the row whose index columns were written last keeps the value, the other row has `NULL` in the index's nullable columns and keeps its other columns. The device that holds the newer claim makes the clear when the older claim reaches it: it writes that row with those columns `NULL` and stamps them as its own write, so applying such a batch leaves local changes to scan and push (`ApplyReport::unique_cleared` counts the cells). A device that holds the older claim holds the newer one until that clear arrives, so a value one device moved from one row to another in two transactions arrives intact whatever order the two transactions arrive in. The device signs the cleared columns with the provider supplied for `LocalWriteKind::UniqueClear`. Without a signer the policy receives the collision in `on_constraint`.

The clear loses nothing: in the same transaction the device records the displaced values, each with the HLC and signature it carried, in the conflict log `haex_conflicts`, a synced table the crate owns. An entry is keyed by table, index, the losing row's key, the claim's HLC and a digest of its displaced cells, so distinct snapshots with the same newest HLC stay separate, and it names the row that kept the value. The entry and the clear travel in one group, and every store ends with the same entry. A transport that lists the tables it scans by hand lists `haex_conflicts` next to `haex_deleted_rows`. `ApplyOutcome::conflicts` lists the conflicts an apply opened on this store, recorded here or received. `db.conflicts(&tables)` reads the open conflicts of the named tables, and `db.resolve_conflict(&tables, &key)` closes one, as a write that syncs; a key of a table not named is `ConflictOutOfScope` and changes nothing. Once the stores have synced, a resolved conflict is closed on every store, and a later detection of the same collision does not open it again; a new collision of the row on that index opens a new one. The tables named are the authorization boundary, and the consumer owns it: it must not reassign a table name to another owner while that table's conflict history remains. Guarded SQL cannot read the log at all (see `write_guarded` below).

**Crossed claims.** When two rows each win one of two disjoint unique indexes, waiting for the other store to release its claim would stall both stores. With a signer for `LocalWriteKind::CrossedClear`, the device clears both losing claims and records both conflicts atomically. Ties and ambiguous transfers go to the constraint policy.

**One row found twice.** An unambiguous collision on a stable merge identity merges the two rows on the device that applies it. Merge identity is decided before any ordinary unique value is cleared. The survivor is the row whose key, as canonical JSON, is the smaller byte string, so every device picks the same one whatever the claims' HLCs. The survivor takes each cell of the merged row that is newer than its own, with that cell's HLC, so last-writer-wins orders it as before. Every foreign key in a synced table that points at the merged row is rewritten to the survivor; a row whose key holds such a reference moves to its new key, merging cell by cell with a row already there. Then the merged row is deleted through the delete log, its entry naming the survivor in `merged_into`. The device writes all of it as its own write, in one group with the survivor, so applying such a batch leaves local changes to scan and push (`ApplyReport::merged` counts the rows). A merge itself records no conflict. An ordinary unique value displaced on the survivor still records one.

A device that still holds the merged row when that delete reaches it, and lets the delete win, first merges the row into the survivor the same way, so its own edits and the references only it knew land on the survivor too; until it holds the survivor, it holds the delete. A merged key keeps no alias: a later change to the merged row follows the delete and resurrection rules of that delete (a newer edit brings the row back, and if it still collides it merges again), and a row created under the merged key after the merge is a new row on every device.

Merging requires a signer for `LocalWriteKind::Merge`. Without one, the collision goes to `on_constraint` and an incoming merge delete acts as a normal delete.

**Derived ids.** A row that more than one store may create under the same natural key, such as a setting every device may write, needs the same key on every store. That key can be the natural key itself, of one column or several, so a derived id is no longer needed to key a row by a natural key. A migration that re-keys a table from a random id to its natural key copies the rows with their HLCs:

```sql
CREATE TABLE prefs_new (device TEXT NOT NULL, name TEXT NOT NULL, value TEXT, PRIMARY KEY (device, name));
--> statement-breakpoint
INSERT INTO prefs_new (device, name, value, haex_hlc_no_sync, haex_column_hlcs_no_sync)
  SELECT device, name, value, haex_hlc_no_sync, haex_column_hlcs_no_sync FROM prefs;
--> statement-breakpoint
DROP TABLE prefs;
--> statement-breakpoint
ALTER TABLE prefs_new RENAME TO prefs;
```

The rows keep their HLCs, so last-writer-wins is unchanged, and every store that runs the migration gives a row the same key. A table a migration creates or rebuilds carries none of the crate's triggers yet; on that open the crate signs again every value of it whose stored signature does not verify, under its HLC, and queues it for resend. A value that has no HLC of its own, such as one of a column that was a key column before the rebuild and so never had one, is given its row's HLC first; otherwise no scan would ship it, and a store without the row could not create it. Dropping the old table writes no delete markers.

A table that keeps a single id column can still derive it. `derived_id(&namespace, &values)` returns a name-based UUID (version 5) of a namespace the consumer chooses per table and of the values, spelled as the crate spells a value everywhere, so `'1'` and `1` differ. Every connection the crate opens has the same function in SQL, `crdt_derived_id(namespace, value, ...)`, also while migrations run, so a migration can give existing rows their id with `SELECT crdt_derived_id('<namespace>', device, name), ...`. The id keeps the natural key out of plain text, but whoever can guess a natural key can check the guess against its id.

**Single-column tables.** A synced table whose only column is its primary key has nothing to ship: the sync unit is one column of one row, so its rows are never returned by `scan_table_for_local_changes`. Give such a table at least one non-key column (a `created_at` is enough) if its rows must reach other devices.

`db.read(|connection| { ... })` runs a closure on a read-only query view. The
view exposes `query_row` and `query_map`; SQLite's `query_only` mode and an
authorizer reject writes, PRAGMA changes, and transaction control, so a read
path cannot bypass the CRDT transformer. The one pragma a read allows is the
read-only `PRAGMA data_version` without an argument, which FTS5 runs on every
read of its table; a `read_guarded` authorizer sees it too.

`db.write_guarded(&guard, |tx| { ... })` and `db.read_guarded(&guard, |connection| { ... })` do the same for SQL from a less trusted caller. The `SqlGuard` carries a SQLite authorizer and an optional progress callback; both are active only while the caller's statement is prepared and stepped, never around the crate's own statements (reading and persisting the HLC, trigger setup, the foreign key check). Trigger bodies are authorized with the trigger name (`z_dirty_<table>_*`) as accessor. On reads the authorizer is combined with the read-only rule. Neither may read the conflict log `haex_conflicts`, which holds displaced values of every table; `Database::conflicts` hands them out for the tables the consumer names. A denial is `SqlGuardDenied`, a second statement in the SQL `MultipleStatements`, and a progress callback returning `true` interrupts the statement (`SqlGuardInterrupted`) and rolls the whole transaction back. `SqlGuard::max_value_bytes` lowers the value limit for the caller's statement (never above `DatabaseConfig::max_value_bytes`); a larger value is `ValueTooLarge`. `query_with_columns` returns the column names also for an empty result.

`db.write_guarded_with(&guard, GuardedWriteOptions { schema_mode, local }, ...)` is for migrations. In every write, guarded or not, a `CREATE TABLE` or `ALTER TABLE` of a synced table recreates its triggers in the same transaction (under the new name after `RENAME TO`), and adding, dropping or renaming a CRDT metadata column is refused. Schema mode switches foreign keys off before the transaction and runs `PRAGMA foreign_key_check` before the commit, failing only on rows the write left without a parent; `tx.copy_rows_verbatim("INSERT INTO __new_x (...) SELECT ... FROM x")` copies a table rebuild with the CRDT columns unchanged and the triggers off, so Drizzle's rebuild sequence neither re-stamps rows nor writes delete markers. Local mode creates tables without CRDT columns and triggers; writes to a table without CRDT columns pass through unstamped, tables with them are still stamped.

**Renamed columns.** A row keeps, per column, the HLC of the column's last write and a signature that covers the column's name. `ALTER TABLE t RENAME COLUMN old TO new` of a synced table, in a schema-mode write or in a consumer migration (on open and through `apply_migrations`), moves both to the new name in the same transaction and signs every value again under it with its HLC unchanged. A rename is not a write: no HLC changes, a store that runs the same rename lists nothing because of it, and a store that asks for everything receives every value under the new name with the time it was written. A column written earlier in the same transaction is signed under the new name at the commit, and a later statement of the same migration writes it under the new name: the table's triggers are set up again right after the rename. Whether a column ships is read from its stored name (`_no_sync`, case-sensitive), however the statement spells it: a column renamed to a `_no_sync` name loses its records and no longer ships, and a column renamed from one gets the baseline of an added column, as does a column a later statement adds under a name the rename freed. A column of a synced table must keep a name of letters, digits, `_` and `-`. A rename sqlparser cannot read is refused in a migration, and so is a `ROLLBACK TO` a savepoint, or a statement the crate cannot read, after a column rename in the same migration. A failed rename or a rolled-back transaction leaves the records under the old name.

**Dropped columns.** A store remembers which columns its synced tables have dropped, whichever way: `ALTER TABLE ... DROP COLUMN` in a migration or a write, a table rebuild that leaves the column out, or a rename to a `_no_sync` name. The column's HLCs, signatures, queued resends and held values go with it. A peer that still has the column keeps sending values for it; once their signature is accepted they are discarded (`SkipReason::DroppedColumn`, `ApplyReport::skipped_dropped_column`) and hold nothing. A value for a column the store never had is held for the migration that adds it, as before. The same name can be added again at any time and any number of times: the drop is then forgotten, and the column starts like every added one, with a baseline that loses to any real write.

Limits: values discarded while the column was gone are not requested again. They come back only when a peer writes or resends them, or is asked for everything. And a value a peer wrote to the old column still counts for the new one of the same name. If the new column means something else, give it a new name. A drop from before 0.10 is not remembered: a value for such a column is held until the column is added or `discard_held` drops it.

**Updates in migrations.** An `UPDATE` in a consumer migration that changes an existing column is no edit made at the time of the migration. The new value gets the HLC right after the one of the value it replaces, so every later edit wins on every store, whenever each store migrates, and stores that migrate the same value end up with the same HLC. The value is queued for resend, which brings it to peers already past the old one. A value the migration leaves equal keeps its HLC, and a column the migration adds and fills gets the baseline. Write such an `UPDATE` so that running it on its own result changes nothing (`SET title = upper(title)`, not `SET n = n + 1`): a store can receive a value another one has migrated already before it runs the migration itself. An `UPDATE` through `Database::write` or a guarded write is an ordinary edit under the transaction's HLC, in schema mode too.

**Renamed tables.** `ALTER TABLE ... RENAME TO` moves the table's recorded deletes to the new name, signs them again under their HLC and queues them for resend, so a row deleted before the rename does not come back from a peer that had not heard of the delete. Several renames in one migration, such as a swap of two names, are followed one by one. A synced table that takes the name of a dropped one does not take its deletes: they are removed. So keep a table rebuild within one migration; if a later one swaps the names, the rebuilt table's recorded deletes are lost.

## HLC order

An HLC is stored as `<time>/<node>`. The crate orders HLCs in one place, `crdt::hlc_order`, for Rust and for SQL: time and node are compared as numbers of any width (by length, then digit by digit), never parsed into a fixed-size integer and never cast to an SQLite integer. Applying, scanning (including the `after_hlc` prefilter) and delete-log cleanup therefore agree on the order. A malformed part counts as zero, so such an HLC loses every comparison. `compute_cutoff` returns a `u64` time; compare it in SQL with `hlc_order::sql_time_lt` and `hlc_order::u64_time_key`. The remaining bound is `uhlc`, whose time is a `u64` (about the year 2106): the crate cannot create or accept a newer timestamp.

## rusqlite version contract

`write` and `read` take and hand out `rusqlite` types (`ToSql`, `Row`), and
`db.with_connection(|connection| { ... })` is exposed behind the
`raw-connection` feature (default off). All consumers of `haex-crdt` in one
dependency tree must resolve to the same `rusqlite` version this crate pins;
otherwise `Connection`'s `ToSql`/`FromSql` types belong to different crate
instances and cannot be passed through the callback. See plan §6.

## Usage scope

A `Database` handle owns one `rusqlite::Connection` behind an internal `Mutex`. The intended shape is **one `Database` per DB file per process**, shared across threads / async tasks via `Database.clone()` — the internal `Arc` makes clones cheap and every clone routes through the same lock.

Opening the same DB file from **two processes** is rejected. As the very first step of `Database::open`, an fs2-backed advisory lock is acquired on `<path>.lock`; a second process (or a second in-process `Database::open` while a live handle still holds the lock) fails immediately with `VaultAlreadyOpenElsewhere`. Different DB files remain independently openable, and the OS releases the lock on process exit so a crash cannot strand a database.

## Signature trust contract

A signature covers the table, the row key, the column, the change's own HLC and its value, never the delivery stamp, so a resend verifies unchanged. Who may sign is the provider's decision alone: the crate asks `verify_column` for every remote change, before the apply transaction opens and again when held groups are retried, and applies only `Valid` changes. During apply, the store signs its own `NULL` clears for `UNIQUE` collisions and the writes it derives for merges: moved cells, rewritten references and the delete. Moved cells keep their original HLC, but the merging store signs and ships them again under the merge group. Values a store held before 0.6 are signed by that store on upgrade, including values it once received from other stores; their origin can no longer be checked. `NoopSignatureProvider` performs no attestation and is available only with the `test-support` feature.

## Roadmap

Extracted from [plan §5](https://github.com/haex-space/haex-vault/blob/main/docs/plans/2026-09-04-haex-crdt-extraction-plan.md). Each slice ends with `cargo test` green.

- [x] **Batch A** — trait foundation, HLC service, transformers, error types (this slice).
- [x] **Batch B** — trigger installer, scanner, cleanup ported and trimmed to the CRDT-generic surface.
- [x] **Batch C** — `database/*` core (read shell, write path with `PostWriteHook`, trigger bootstrap) ported.
- [x] **Batch D** — migrations engine with two journals (`haex_crdt_migrations_no_sync` crate-owned, `haex_app_migrations_no_sync` consumer-owned) and SHA-256 drift detection.
- [x] **Batch E** — apply pipeline with all-or-nothing signature preflight per plan §4.2.
- [x] **Batch F** — public `Database` facade (`src/database/`) tying `DatabaseBootstrap`, `SignatureProvider`, `MigrationSource` and the SQLCipher key together, with `install_crdt` backfill contract per plan §6.
- [x] **Batch F.5** — port haex-vault's `vault_lock.rs` to `src/db/lock.rs`; wired into `Database::open` as the first step so cross-process (and in-process concurrent) opens fail fast with `VaultAlreadyOpenElsewhere`.
- [x] **Batch G** — plan §8 end-to-end acceptance test in `tests/end_to_end.rs`: two `Database`s on two SQLCipher files, backfill on A, plain install on B, local write → scan → apply → readback. It also verifies provider-authoritative device IDs by reopening each file with the other replica's provider. Gated behind `raw-connection` since the local write goes through `with_connection`. The true "consumable from a tagged git commit" check lands with the `v0.1.0` tag in Batch H.
- [x] **Batch H** — dual-licensed MIT OR Apache-2.0, CI on GitHub Actions (fmt + clippy + tests on base and `raw-connection` feature configs, plus the plan §8 acceptance test), `v0.1.0` tag on the merge commit.

## Sequence deviation from plan §7

The [extraction plan §7](https://github.com/haex-space/haex-vault/blob/main/docs/plans/2026-09-04-haex-crdt-extraction-plan.md) proposes a three-step sequence:

1. Introduce traits inside `haex-vault` first (in-place refactor, no new repo).
2. Cut a sub-crate under a `haex-vault` Cargo workspace.
3. Move the sub-crate to a standalone repo, preserving git history via `git filter-repo`.

This repository skipped Steps 1 and 2 by explicit operator direction. Tradeoff: no git history from haex-vault 2.x (clean-start), no continuous-integration safety net during the extraction (haex-vault 2.x's tests aren't re-running against the moving code), and trait shapes are validated by the ported tests here rather than by the existing haex-vault 2.x test suite. Trait ergonomics may need adjustment when haex-vault 2.x and `haex-vault` 3.x first integrate.

## License

Dual-licensed under either of

- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)

at your option. Redistributors must comply with the applicable license terms, including retaining applicable copyright, patent, trademark, and attribution notices and adding prominent notices to modified files as required by Apache-2.0. `haex-vault` did not have a `LICENSE` file at extraction time (plan §9 called this a to-be-settled item); this crate settles it here.

### Contributions

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual-licensed as above, without any additional terms or conditions.
