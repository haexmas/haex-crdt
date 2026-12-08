# Research: Concurrent UNIQUE claims converge by LWW

The Technical Context has no open question; the semantic choices come from
the operator (spec Input and Assumptions). This file records the design
decisions behind them.

## R1: Which store writes the clear

- **Decision**: only a store whose row holds the newer claim clears, and it
  clears the incoming older claim. A store that holds the older claim and
  receives the newer one holds the newer one (spec 002) and waits.
- **Rationale**: the clear must not override a legitimate release. When B
  moves `mail` from `x` to `y` in two transactions and A receives `y =
  mail` first, A's `x = mail` is older than the incoming claim. Clearing
  `x` on A would stamp `x.email = NULL` newer than B's release `x.email =
  old`, and `old` would be lost on every store. Holding instead lets the
  release arrive and free the value. In a true collision the store with the
  newer claim exists, sees the older one arrive and clears it; that clear
  then frees the held group on the other stores.
- **Alternatives considered**:
  - The receiver of the newer claim clears its own older row. Rejected: the
    move case above loses data. The prototype's first version did this and
    the existing held-constraint tests failed.
  - Keep spec 002's hold for every collision. Rejected: two stores never
    converge, and in peer sync later groups on both rows wait forever.
  - Rename the older claim (append a suffix). Rejected: invents data the
    consumer did not write, and a suffix can collide again.

## R2: What counts as a claim's HLC

- **Decision**: the newest HLC among the row's cells in the index's
  columns, each read the way the scanner ships it (`shipped_hlc`: the
  column's own HLC, the row HLC only if the column map is empty). For the
  incoming row: the newest HLC among its staged index columns, falling back
  to the stored cell for an index column the group does not write.
- **Rationale**: every store must compute the same comparison from the same
  cells, or FR-007 fails. The shipped HLC is the one other stores see.
- **Alternatives considered**: the row HLC. Rejected: it moves with edits
  to unrelated columns, so an edit to `title` would make an old slug claim
  look new.
- **Change to the prototype**: for an index column the group does not
  write, the prototype takes the stored value but not the stored cell's
  HLC. For a single-column index that changes nothing; for a composite index
  the incoming claim could look older than it is on the receiving store and
  newer elsewhere. The implementation reads the stored cell's HLC too, from
  the same `parse_column_hlcs` helper.

## R3: A holder whose cells carry no HLC

- **Decision**: the incoming claim counts as newer, so nothing is cleared
  and the group is held.
- **Rationale**: holding is the conservative outcome of spec 002; clearing
  on a guess could lose data.

## R4: Where the rule runs

- **Decision**: in `run_phase`, after the existing `UNIQUE`/PK retry rounds
  and before `report_refused`. The refused plan is rewritten and attempted
  again in the same savepoint scheme; after a successful write the cleared
  columns are stamped.
- **Rationale**: a release later in the same batch must land without a
  clear (spec edge case), and the retry rounds already handle that. Running
  inside the phase keeps the group whole: either the rewritten row lands
  with the rest of its group or the group goes to the policy.
- **Alternatives considered**: a policy hook (`on_constraint` returning a
  new decision). Rejected: every consumer would need the same code
  (SC-004), and the policy sees no plan to rewrite.

## R5: How the clear is stamped and signed

- **Decision** (revised after spec 003): one HLC of this store just
  after the newest claim (`timestamp_after_and_persist`), written into the
  HLC map of each cleared column and as the row HLC if newer; the table is
  marked dirty; the cleared columns are then signed with
  `sign_stored_columns` and the provider the policy hands over as
  `ApplyPolicy::local_signer`. A policy without one gets no clear.
- **Rationale**: since spec 003 a peer refuses an unsigned change, so the
  clear must carry this store's signature or it never converges (the model
  and the unit tests diverge without it). The clear is a write of this
  store, decided by the merge rule, with the value `NULL`: signing it does
  not sign a peer's value, which spec 003 forbids. The stamp sits just
  after the claims rather than at the wall clock, so a write a peer made
  after them and has not sent yet still wins LWW against the clear.
- **Alternatives considered**: a signer parameter on
  `apply_remote_changes_with` (breaks every caller for one rare write);
  signing in `SignatureApplyPolicy::after_row` (a hook must not invoke
  local signing, spec 003 trust contract); shipping unsigned as before
  spec 003 (refused by every peer).

## R6: Which indexes are eligible

- **Decision**: `pragma_index_list` entries with `unique = 1`, `origin <>
  'pk'` and `partial = 0`; columns from `pragma_index_info`, skipping
  indexes with an expression column; nullability from `pragma_table_info`.
  An index without a nullable column is not eligible.
- **Rationale**: a partial index's collision depends on a `WHERE` the crate
  would have to evaluate; an expression index has no column to clear; a
  `NOT NULL` column cannot be cleared without inventing a value (US3).

## R7: Shape of the counter

- **Decision**: `ApplyReport::unique_cleared: usize`, the number of cells
  set to `NULL` by clears in the call. The incoming changes of those cells
  keep counting in `applied` as today (their row landed);
  `unique_cleared` tells how many of them landed as `NULL`.
- **Rationale**: the spec asks for cells (FR-006); the other counters count
  column changes too. A consumer that logs the report sees a non-zero value
  and knows the next scan has a clear to push.
- **Alternatives considered**: a list of cleared rows in `ApplyOutcome`.
  Deferred: no consumer needs the detail yet; it can be added without
  breaking.

## R8: Bound on resolution rounds

- **Decision**: at most 16 rounds per refused row, each resolving one
  colliding index; past that the row goes to the policy.
- **Rationale**: each round clears at least one index, so a table needs as
  many rounds as it has colliding indexes; the bound only stops a loop that
  should not happen.
