# Feature Specification: Sign again the values a store's provider rejects

**Feature Branch**: `010-resign-rejected-values`

**Created**: 2026-12-15

**Status**: Draft

**Input**: Gap found while haex-vault adopts 0.6 (its spec 118, user story 4). A consumer's first open after the update
signs every value of the store, and the values other stores wrote too (spec 003, research R8). The consumer's provider
then refused those signatures, because a signature of the format it used claims authorship. The consumer fixes its
provider so that it signs foreign values in a format of their own. The values already stored keep the old signatures,
the pass that wrote them never runs again, and no other store accepts them.

## Context

The upgrade pass of spec 003 runs once per store (`signatures_upgrade = complete`) and signs every value with the
provider of that open. A table a migration rebuilt gets its values signed again when their stored signature does not
verify (spec 005), but that routine runs inside the open and only for tables without triggers. There is no way for a
consumer to say, later: "my provider changed what it accepts, sign again what it now rejects".

## User Scenarios & Testing _(mandatory)_

### User Story 1 - A consumer signs again the values its provider rejects, once (Priority: P1)

A consumer calls one method after opening its store. Every value whose stored signature its provider's check rejects is
signed again with the provider's `sign_column`, under the HLC it has, and queued for resend. Values whose signature
verifies stay untouched. A key names the pass, so a second call with the same key does nothing.

**Why this priority**: Without it, a consumer that corrects its provider has to rebuild every store, or live with values
no other store accepts.

**Independent Test**: A store holds values with a stored signature the provider rejects, values with a signature it
accepts, and values it cannot tell. The method signs the rejected ones again and leaves the rest as they were.

**Acceptance Scenarios**:

1. **Given** values whose stored signature the provider's check answers `Invalid`, **When** the consumer calls
   `resign_rejected_once("k")`, **Then** each is signed again by `sign_column`, keeps its HLC, is queued for resend
   under a delivery HLC of its own, and the call returns how many it signed.
2. **Given** values whose stored signature verifies, **Then** their signature, HLC and resend state do not change.
3. **Given** a value whose signer the provider does not know (`UnknownSigner`), **Then** it is left as it is: only the
   provider can say that a signature is wrong, and an unknown key is not.
4. **Given** the call has finished for the key `"k"`, **When** it is called again with `"k"`, **Then** it signs nothing
   and returns 0. **When** it is called with another key, **Then** it runs again.
5. **Given** the pass was interrupted after some batches, **When** it is called again with the same key, **Then** it
   goes on after the last committed batch and signs no value twice.
6. **Given** a store with no value rejected, **When** the method runs, **Then** it records the key and returns 0.

---

### Edge Cases

- **A removed device's value.** A stored value of a removed device that is past its limit is rejected by the provider
  too, and the pass would sign it again as the consumer's own. The crate cannot tell it from a foreign value; the
  consumer's `sign_column` decides what it vouches for, and a consumer with removed devices has to say so in its own
  rules.
- **A value without an own HLC** (a former key column) is given its row's HLC first, as in the rebuilt-table routine.
- **A table without CRDT triggers or columns** is skipped, as in the upgrade pass.
- **A fresh store** has nothing rejected; the call records the key.
- **Held groups** are not touched: they have not applied, and a consumer's provider decides about them on retry.

## Requirements _(mandatory)_

### Functional Requirements

- **FR-001**: `Database` MUST offer `resign_rejected_once(&self, key: &str) -> Result<usize>`.
- **FR-002**: The first call for a key MUST sign again, with the store's provider, every value whose stored signature
  `verify_column` answers `Invalid`, and MUST return how many.
- **FR-003**: It MUST NOT change a value whose signature verifies, or whose verdict is not `Invalid`, and MUST NOT
  change any HLC.
- **FR-004**: It MUST queue every value it signed for resend, each row under a delivery HLC of its own, like the upgrade
  pass.
- **FR-005**: It MUST record the key in the store's configuration in the transaction that signs the last batch of the
  pass, so a later call with the key does nothing.
- **FR-006**: It MUST work in batches of rows, each batch in its own `IMMEDIATE` transaction that records its cursor, so
  an interrupted pass resumes and holds no more than one batch in memory.
- **FR-007**: A key MUST be at most 64 bytes of printable ASCII, otherwise the call MUST fail before it writes.

### Key Entities

- **Rejected value**: a stored value whose signature the provider's check answers `Invalid`.
- **Pass key**: the consumer's name for one run of the pass; one record per key in the store's configuration.

## Success Criteria _(mandatory)_

### Measurable Outcomes

- **SC-001**: After the call, every previously rejected value of a test store verifies under the provider, and no
  other value changed.
- **SC-002**: A second call, in the same open or after a reopen, writes nothing.
- **SC-003**: An interrupted pass resumes, and the total signed equals that of an uninterrupted one.

## Assumptions

- **The provider's check is the judge.** The crate runs `verify_column` on the stored signature with the value's
  preimage and acts on `Invalid` only.
- **The consumer calls it after the open**, when its provider knows its signers.
- **Out of scope**: choosing which values a consumer should vouch for, held groups, and a switch that runs the pass on
  every open.
