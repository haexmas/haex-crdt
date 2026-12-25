# Feature Specification: Signed changes

**Feature Branch**: `003-signed-changes`

**Created**: 2026-12-08

**Status**: Draft

**Input**: Operator direction, condensed from the discussion of #82 and #85: every change that leaves a store carries a valid signature, made when the value is written; a remote change without a valid signature is refused, and the refusal blocks as little as possible; values a store already holds are signed by that store once, on upgrade, from then on everything is done right; the no-op signature provider is a bug as a production option; and the restamp of a row kept against an older delete, which made a store sign values it never wrote, is replaced by resending the original values.

## Context

Every column change carries an optional signature. It covers the table, the
row key, the column, the column's HLC and the value, so a signature made for
one HLC does not match the same value under another.

Today the signatures protect nothing:

- **An unsigned change is accepted.** The crate asks the signature provider
  only about changes that carry a signature. Anyone between two stores (a
  relay, or whoever controls it) can strip the signature from a change, alter
  it, and the receiving store applies it.
- **Local writes are not signed.** The crate signs only once, when sync is
  installed over existing rows. A later write gives a column a new HLC and
  leaves its old signature in place, so the next scan ships a signature that
  does not match. A peer with a real provider refuses it.
- **One bad signature refuses the whole batch.** Every retry of that batch
  fails the same way, so sync with that peer stops.
- **The no-op provider is a public production option.** It signs with empty
  payloads and accepts unsigned changes. Its contract asks for an
  authenticated transport, but nothing enforces that, and haex-vault, the one
  consumer, uses it.
- **A row kept against an older delete is restamped.** The store that keeps
  the row gives the columns the deleting store lost a new HLC of its own, so
  they ship again. Since #85 the restamped columns lose their signatures and
  ship unsigned. A restamp also turns an old value into a new write, which
  can win over a concurrent edit that has not arrived yet.

The delete log keeps only the table and key of a deleted row, never its
values. Once a store applied a delete, it cannot give the row's values to
anyone. The only store that reliably holds them is one that kept the row
because a newer write of it beat the delete.

## Terms

- **Signer**: the identity whose key made a signature. The consumer's
  signature provider knows which signers belong to a vault; the crate does
  not.
- **Origin**: the store whose HLC a change carries. Signer and origin can
  differ: a store signs values of other origins on upgrade (User Story 3) and
  forwards their signatures when it resends them (User Story 4).
- **Transaction group**: all changes of one batch that carry the same HLC.
- **Verdict**: the provider's answer for one signature: valid, unknown signer,
  or invalid (which includes a signer whose membership was revoked).
- **Resend**: a store ships column changes again unchanged, with their
  original HLC, value and signature.
- **Delivery stamp**: an HLC of the store that ships a change, used only to
  decide which changes a peer still has to receive. For a resent change it
  is the resending store's; the change's own HLC stays the original.

## User Scenarios & Testing *(mandatory)*

The users of this feature are developers who build an application on the
crate, and through them the people whose data that application syncs.

### User Story 1 - Every value a store ships is signed when it is written (Priority: P1)

A developer writes to the store as before. Every write signs each column it
changes, in the same transaction, with the store's key. That covers every
way to write: the crate's write calls, migrations, direct SQL on a raw
connection, upserts, and the delete log. A scan therefore never ships a
column with a missing signature or one that does not match its HLC and
value.

**Why this priority**: Refusing unsigned changes (User Story 2) is only
possible once every honest store signs everything it ships.

**Independent Test**: Write to a store through every write path, scan every
table, and verify each shipped change's signature with the store's provider.
All verify.

**Acceptance Scenarios**:

1. **Given** a store with a signing provider, **When** a write inserts a
   row and its transaction commits, **Then** every column of the row carries
   a signature over its HLC and value, and no state in which it did not was
   ever committed.
2. **Given** a signed row, **When** a write changes one column, **Then**
   that column carries a new signature over its new HLC, and the other
   columns keep theirs.
3. **Given** an upsert that sets a column to the value it already holds,
   **When** it stamps that column, **Then** the column carries a signature
   over the new HLC.
4. **Given** a delete, **When** it writes the delete-log entry, **Then** the
   entry's columns are signed like any other write.
5. **Given** a provider that cannot sign (for example a locked key), **When**
   a write is attempted, **Then** the write fails and nothing is stored, so
   no unsigned value can come into being.

---

### User Story 2 - A change without a valid signature is refused, and only that change's group (Priority: P1)

A developer applies remote batches as before. Every change in a batch is
checked, including changes that carry no signature. A transaction group
with a missing or invalid signature is refused and reported; the rest of
the batch applies. A group signed by a signer the provider does not know
yet is held, and applies once the provider knows the signer.

**Why this priority**: It closes the hole an attacker between stores can
use today, and it keeps one forged or broken change from stopping sync.

**Independent Test**: Apply one batch holding a valid group, a group with a
stripped signature, a group with an altered value, and a group from a
signer the provider does not know yet. Only the valid group applies; the
second and third are refused and reported; the fourth is held, and applies
after the provider learns the signer and the store retries.

**Acceptance Scenarios**:

1. **Given** a batch with one group whose change carries no signature,
   **When** it is applied, **Then** that group is refused, the outcome names
   it with the reason, and every other group of the batch applies.
2. **Given** a group with a change whose value or HLC was altered after
   signing, **When** it is applied, **Then** the group is refused and
   reported as a security event.
3. **Given** a group signed by a signer whose membership was revoked,
   **When** it is applied, **Then** it is refused and reported as a security
   event.
4. **Given** a group signed by a signer the provider does not know yet,
   **When** it is applied, **Then** it is held, and the outcome names the
   reason.
5. **Given** that held group, **When** the provider learns the signer and
   the store retries its held groups, **Then** the group applies.
6. **Given** a group refused for its signature, **When** the call
   commits, **Then** progress for that delivery origin does not advance from
   the batch, because the rejected signature cannot authenticate its
   delivery frontier; a retry may refuse the group again until an honest
   copy arrives as a resend.

---

### User Story 3 - An existing store is signed once on upgrade (Priority: P1)

A developer upgrades an existing store. Opening it with the new version
signs every value the store holds with the store's own key, under each
value's existing HLC. Values that came from other stores are signed too:
where a value came from can no longer be proven, and from then on
everything is signed correctly. No value gets a new HLC, so which value
wins where does not change.

**Why this priority**: Without it, every existing vault would be refused by
its own peers after the upgrade.

**Independent Test**: Open a store written by the previous version, with
values of several origins and unsigned or stale signatures. After opening,
scan every table: every change verifies, every HLC is unchanged, and the
table contents are identical to before.

**Acceptance Scenarios**:

1. **Given** a store from the previous version, **When** it is opened with
   the new version, **Then** every value carries a signature of this store
   over its existing HLC and value.
2. **Given** the same store, **When** the upgrade has run, **Then** every
   row and every HLC is unchanged.
3. **Given** an upgrade interrupted by a crash, **When** the store is opened
   again, **Then** the upgrade completes, and no unsigned value was shipped
   in between.
4. **Given** held groups kept by the previous version, **When** the store is
   upgraded, **Then** they are signed like the stored values and stay held.
5. **Given** an upgraded store, **When** it is opened again, **Then** nothing
   is signed a second time.
6. **Given** a store that is not upgraded yet and sends unsigned changes,
   **When** an upgraded store receives them, **Then** it refuses and reports
   them; **When** the sender has upgraded, **Then** it ships its values
   once more, signed, and the upgraded store applies them.

---

### User Story 4 - A row kept against an older delete reaches the deleting store whole (Priority: P2)

Store A deletes a row; store B updates it later. B keeps the row because
its update is newer than the delete. A brings the row back from B's newer
columns but has lost the older ones. B resends those older columns
unchanged, with their original HLC, value and signature. A accepts them
even though they are older than its delete, because a newer column has
brought the row back. Nothing is restamped and nothing is re-signed.

**Why this priority**: It replaces the restamp, which shipped unsigned
values and could make an old value win over a concurrent edit. It depends
on User Stories 1 and 2 for the signatures it forwards.

**Independent Test**: A deletes a row, B updates one of its columns later,
they sync. Both end with the whole row; every column on A carries its
original HLC and a signature that verifies; no column on B has a new HLC.
A concurrent edit of another column by a third store, with an HLC between
the old value and B's update, wins on every store.

**Acceptance Scenarios**:

1. **Given** B keeps a row against A's older delete, **When** B applies the
   delete, **Then** B schedules a resend of every column of the row it
   ships, the ones newer than the delete included, because one of them is
   not newer, and gives no column a new HLC.
2. **Given** A holds the row brought back by B's newer column, **When** the
   resent columns arrive, **Then** A applies them under their original HLC,
   by the normal rule of the newer value winning.
3. **Given** the resent columns arrive before B's newer write, **When** A
   applies them, **Then** the resend brings the row back whole on its own,
   since it carries the newer column too; nothing is dropped as shadowed by
   the delete. *(Amended during implementation, see research R10: a hold
   until a newer write arrives would never end for a row whose delete wins
   for good.)*
4. **Given** A's progress for an origin is already past the original HLC of
   a resent column, **When** A syncs with B or through a relay, **Then** the
   resent column still reaches A.
5. **Given** a resent column whose required cell A still lacks, **When**
   nothing else arrives, **Then** the row stays held and is visible among
   the held groups; nothing is lost and nothing is invented.
6. **Given** several stores that kept the row, **When** each resends the same
   columns, **Then** A applies them once and the duplicates change nothing.
7. **Given** a replay of the same delete on B, **When** every lost column was
   already resent, **Then** B schedules nothing again.

---

### User Story 5 - Signing cannot be switched off in production (Priority: P2)

A developer configuring a store must give it a provider that signs and
verifies. The no-op provider is no longer offered to applications; it
exists only for the crate's own tests and for test builds of consumers.

**Why this priority**: As long as an unsigned mode is one line of
configuration away, the guarantees of User Stories 1 and 2 hold only by
convention.

**Independent Test**: An application build cannot name the no-op provider;
a test build can.

**Acceptance Scenarios**:

1. **Given** an application build, **When** it configures a store, **Then**
   it must give a provider that signs, and there is no unsigned option.
2. **Given** a test build, **When** it needs a store without keys, **Then**
   it can still use the no-op provider.

### Edge Cases

- **Signer differs from origin.** A store signs values of other origins on
  upgrade and forwards their signatures on resend. Verification accepts any
  signer the provider accepts, whatever the change's origin.
- **Unknown signer that never becomes known.** The group stays held and is
  visible among the held groups, within the hold limits of 0.6; a consumer
  can discard it.
- **Signer revoked after its groups were applied.** Applied values stay;
  only groups that arrive or are retried after the revocation are refused.
- **Revoked signer of a held group.** When the store retries, the group is
  refused and reported.
- **Signature on an older format.** It is refused. The untyped BLOB format of
  versions before 0.5.0 signs the same bytes as a TEXT value in the current
  format, so accepting it would let a signed text be replayed as a BLOB
  (spec 013, FR-003). After the upgrade every local value is signed in the
  current format.
- **Partly refused row.** Two groups build one row; one is refused. The row
  stays as the other group alone leaves it, or that group is held for an
  incomplete row, as in 0.6.
- **Key unavailable at open.** The upgrade of User Story 3 cannot run; the
  store opens for reading only, or not at all, and says why.
- **Delete-log entries and held groups.** They are changes like any other:
  signed on write, verified on receipt, signed on upgrade.
- **Mixed versions.** An upgraded store refuses unsigned changes from a
  store not yet upgraded and reports them; they arrive signed once that
  store has upgraded (FR-015, FR-016).

## Requirements *(mandatory)*

### Functional Requirements

**Signing local writes**

- **FR-001**: Every write MUST sign each column it stamps over the
  column's table, row key, name, HLC and value, before its transaction
  commits and inside it, so no unsigned value is ever committed. The
  signatures of one transaction MAY be made together at its commit.
- **FR-002**: FR-001 MUST hold for every write path: the crate's write
  calls, schema-mode writes, migrations, direct SQL on a raw connection,
  upserts, and delete-log entries.
- **FR-003**: A write MUST fail without effect when the provider cannot
  sign.
- **FR-004**: A scan MUST never ship a column whose signature is missing or
  does not match its HLC and value; such a column is an error the crate
  reports, not a change it ships.

**Verifying remote changes**

- **FR-005**: Every remote change MUST be checked, including changes that
  carry no signature; a missing signature counts as invalid.
- **FR-006**: The provider MUST give one of three verdicts per signature:
  valid, unknown signer, invalid. Revoked signers are invalid.
- **FR-007**: A transaction group with an invalid change MUST be refused as
  a whole and reported with its origin, HLC and the reason; the other groups
  of the batch MUST still apply.
- **FR-008**: A refusal for an invalid signature MUST be reported so a
  consumer can tell it apart from every other refusal and treat it as a
  security event.
- **FR-009**: A group with a change from an unknown signer, and no invalid
  change, MUST be held with that reason and retried by the store's existing
  retries; the consumer MUST be able to trigger a retry when its provider
  learns new signers.
- **FR-010**: A batch containing a group refused for its signature MUST NOT
  advance progress for that delivery origin. `delivered_at` is not signed,
  so a rejected group cannot authenticate the frontier. Groups refused for
  a full hold scope keep the floor of 0.6.
- **FR-011**: The checks MUST run before the apply transaction opens, as
  today, so a refusal writes nothing.

**Upgrade**

- **FR-012**: Opening a store from the previous version MUST sign every
  stored value with the store's key under its existing HLC, and change no
  value and no HLC.
- **FR-013**: The upgrade MUST also sign the changes of held groups.
- **FR-014**: The upgrade MUST be atomic or resume after an interruption,
  and MUST run once. It MUST commit in batches of bounded size and resume
  after the last committed batch, so a large table neither has to fit in
  memory nor starts over after an interruption.
- **FR-015**: After its upgrade, a store MUST ship every value it holds
  once more, signed, as a resend, so peers that refused them unsigned
  (FR-016) receive them, including values of stores that never upgrade.
  (Refined during planning from "its own values", research R8.)
- **FR-016**: There is no transition window. An upgraded store MUST refuse
  every unsigned change, also from stores not yet upgraded. Their changes
  reach upgraded stores once they have upgraded themselves (FR-015): later,
  but not lost.

**Resend instead of restamp**

- **FR-017**: A store that keeps a row against an older delete MUST NOT
  give any column a new HLC and MUST NOT sign any value for it.
- **FR-018**: It MUST resend every column of the row that is not newer than
  the delete, with its original HLC, value and signature, together with
  the row's columns that are newer than the delete, in one delivery.
- **FR-019**: A store MUST accept a column older than its delete of the row
  when the row exists again, or when a newer column in the same apply
  brings it back. A column that does neither is shadowed by the delete as
  in 0.6: the delete wins for good. *(Amended during implementation, see
  research R10.)*
- **FR-020**: Resent columns MUST reach a store whose progress for their
  original origin is already past their HLC, over a relay and between
  peers. They travel as a delivery of the resending store: each carries a
  delivery stamp of that store, which decides delivery and progress, while
  its original HLC, value and signature stay unchanged and alone decide
  which value wins and whether the signature verifies. The same applies to
  the values a store ships once more after its upgrade (FR-015).
- **FR-020a**: A change that is not resent carries no separate delivery
  stamp, or one equal to its HLC; delivery and progress behave for it as in
  0.6.
- **FR-021**: A replay of the same delete MUST NOT schedule a resend of a
  column that was already resent. A newer delete the row is kept against
  MUST schedule it again, also when an earlier resend of it is still
  queued: the deleting store may have received that one before it deleted
  the row. To tell the two apart by HLC, a store's clock MUST move past
  the delivery stamp of every resend it takes in, also one that changes
  nothing there; a refused one MUST NOT move it.
- **FR-022**: The restamp of #82 and #85 MUST be removed.

**Provider**

- **FR-023**: The no-op provider MUST NOT be available to application
  builds; it MUST stay available to tests.
- **FR-024**: The crate MUST document the provider contract: what is
  signed, the three verdicts, and that a missing signature is invalid.

### Key Entities

- **Column signature**: the signer's attestation of one column's table, row
  key, name, HLC and value. Stored with the column, shipped with its change,
  forwarded unchanged on resend.
- **Verdict**: valid, unknown signer, or invalid, per signature, given by
  the consumer's provider.
- **Refused group**: a transaction group with an invalid change, reported
  with origin, HLC, reason and whether the reason is a signature.
- **Resend entry**: a column a store must ship again unchanged, because a
  deleting store lost it or because peers refused it unsigned before the
  upgrade; shipped under a delivery stamp of this store.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: In a test that writes through every write path and scans
  every table, 100% of shipped changes verify.
- **SC-002**: In a test batch of 1,000 groups with 10 invalid or unsigned
  groups spread through it, exactly the 990 valid groups apply and exactly
  the 10 are reported, in one call.
- **SC-003**: The random sync model of #82 and the convergence test of 0.6,
  run with a signing provider, converge in every scenario, with every value
  on every store verifying and no value carrying an HLC that no write
  created.
- **SC-004**: Upgrading a store of 100,000 values from the previous version
  leaves every row and HLC identical and every value verifying.
- **SC-005**: Writing 10,000 rows of 10 columns in one transaction with
  64-byte signatures takes at most 70% longer than the same write with
  signing switched off, plus the provider's own time to sign those 100,000
  columns together. (Revised from 5% after measurement, 2026-12-08: storing
  the signatures alone costs more; see `cost.md`.)
- **SC-006**: A forged or stripped change never stops sync: in every test,
  the valid changes of the same batch and of later batches apply.

## Assumptions

- **Trust model.** Every store of a vault is equally trusted to write any
  value. A valid signature proves that a member of the vault made or
  forwarded the change, not which device first wrote the value; the upgrade
  of User Story 3 and the resend of User Story 4 rely on that.
- **Membership is the consumer's business.** The provider knows the
  signers of a vault, learns new ones and revokes old ones; the crate acts
  only on the verdict.
- **Applied values are not undone.** Revoking a signer does not remove what
  it wrote before.
- **haex-vault moves to a real provider** with the device key, as part of
  adopting this version; that work is in haex-vault, not here.
- **The relay forwards changes it cannot read** and needs no keys. It
  delivers by delivery stamp; the store that ships a change is always the
  origin of its delivery stamp, so the relay needs to accept no change on
  behalf of another store.
- **This is a breaking release**: the provider contract, the refusal
  outcome and the no-op provider change. It was released as 0.6.0,
  together with held changes (spec 002).

## Dependencies

- Held changes and per-origin progress from 0.6 (spec 002), for holding
  groups from unknown signers and resent columns that arrive early.
- #85, which removes the re-sign API and drops the signatures of restamped
  columns; this feature removes the restamp itself.
- Consumer and relay changes to carry the delivery stamp (FR-020) and to
  pull by it.
