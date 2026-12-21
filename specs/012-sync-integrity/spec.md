# Feature Specification: Preserve data during sync

**Feature Branch**: `012-sync-integrity`

**Created**: 2026-12-21

**Input**: Repair the data-loss, convergence and documentation defects reproduced in the review of 0.8.0.

## User Scenarios & Testing

### User Story 1 - Keep distinct records and displaced values (Priority: P1)

Moving an address between existing contacts must keep both contacts. A duplicate created offline
under a stable identity still merges. A user must be able to recover a displaced unique value.

**Independent test and acceptance scenarios**

1. Alice releases an address, then Bob receives it. A peer receiving the assignment before
   the release keeps both contacts when the release arrives.
2. A duplicate contact also loses a slug to a third contact. Every store can recover the slug
   from the conflict for the surviving contact.
3. Two records claim the same slug and code with different winners. Each keeps its newer
   claim and the two displaced values remain available after exchange.

### User Story 2 - Keep pending changes across interrupted pulls (Priority: P1)

A device awaiting a schema update must retain its complete pending change.

**Independent test**: Receive three fields, then a repeat of only two from a different peer.
Disconnect and add the third field. The original three values must be available on retry.
Explicit replacements requested by the consumer must still work.

### User Story 3 - Keep links and stable identity (Priority: P1)

A parent merge must preserve all existing links, including links by an alternative name.
A supported key must identify the same record during storage, forwarding and deletion.

**Independent test and acceptance scenarios**

1. Send a duplicate and its note together. The note points to the survivor immediately.
2. Merge a contact referenced by its old alias. Every card still finds a contact.
3. A key whose spelling varies only by case cannot cause a failed verification on forwarding
   or resurrect a deleted record. Unsupported key definitions must fail explicitly.
4. A join with only key fields must have a supported way to sync or be diagnosed at setup.

### Edge Cases

Cover both arrival orders, repeated batches, missing fields, explicit refetch, different
winners across two uniqueness rules, and a change arriving after a deletion.

## Requirements

### Functional Requirements

- **FR-001** Preserve established distinct contacts on reassignment. Defer ambiguous collisions
  until safe to resolve. Document which identities may be automatically merged.
- **FR-002** Decide identity before clearing ordinary unique values. Keep a recoverable conflict
  for each displaced claim and propagate it alongside the clear.
- **FR-003** Resolve crossed unique claims without permanent mutual waiting. Respect the
  consumer's separate permissions for single-row clears, crossed clears and merges.
  If a required signer becomes unavailable mid-write, roll back the batch.
- **FR-004** A partial replay cannot remove a pending field or release an incomplete group.
  Respect explicit replacement, verification and storage limits.
- **FR-005** Preserve primary and alternative references in either merge direction.
- **FR-006** Support only key definitions for which equality is consistent throughout sync.
- **FR-007** Prevent silent omission of key-only joins and give a working schema example.
- **FR-008** Align installation guidance and the release history with the shipped version.

### Key Entities

A claim is a row's ownership of a unique value. A pending group contains related changes
that must land together. A merge unifies records that represent the same identity.

## Success Criteria

- **SC-001** All nine reproduced scenarios have automated checks for their expected outcomes.
- **SC-002** In the transfer and mixed-conflict cases, both orders preserve every expected
  record and displaced claim. No orphan remains after the reference cases.
- **SC-003** The two corrected documentation examples match the release and its stored data.

## Assumptions

This revises specs 002, 004 and 011 where their collision or replay rules conflict with the
above outcomes. Consumers can migrate unsupported schemas before upgrade. Recovery of
values already lost on every replica and a general-purpose undo history are outside this repair.
