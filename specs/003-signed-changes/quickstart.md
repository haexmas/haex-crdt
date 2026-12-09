# Quickstart: validating signed changes

Run from the repository root, in the dev shell (`nix develop`).

```sh
cargo test --features raw-connection,test-support signed
cargo test --features raw-connection,test-support resend
cargo test --features raw-connection,test-support upgrade
cargo test --test sync_model --features raw-connection,test-support
cargo test --test held_changes_convergence --features raw-connection,test-support --release
cargo test --release --features raw-connection,test-support --test sign_cost -- --ignored --nocapture
cargo clippy --all-targets --features raw-connection,test-support -- -D warnings
cargo clippy --all-targets --features test-support -- -D warnings
python3 .code-checks/check.py
```

## Scenarios and where they are checked

| Scenario | Expected outcome | Spec |
|---|---|---|
| Insert, update, upsert, delete through `write`, `write_guarded`, a migration and a raw-connection autocommit statement | every scanned change verifies with the test signer | US1, FR-001, FR-002, SC-001 |
| Provider fails to sign | the write returns an error, nothing is stored | US1-5, FR-003 |
| A crate path that leaves a column unsigned (test-only hook) | the commit is vetoed | FR-001 |
| Column with an entry in the HLC map but no signature (written behind the crate's back) | the scan returns an error naming it | FR-004 |
| Batch: valid, stripped, altered, unknown-signer group | valid applies; stripped and altered refused as `Signature`; unknown signer held; a signature refusal does not advance its delivery origin's progress | US2, FR-005 to FR-010 |
| Provider learns the signer, `retry_held()` | the held group applies | US2-5, FR-009 |
| Provider revokes the signer of a held group, `retry_held()` | the group is refused as `Signature` | edge case |
| 1,000 groups, 10 invalid spread through | 990 apply, 10 reported, one call | SC-002 |
| Store with values of three origins and no signatures, as 0.5 left it (simulated: a current store with its signing state removed), opened again | every value verifies, every HLC and row unchanged, every value queued once; second open signs nothing | US3, FR-012 to FR-015, SC-004 |
| Upgrade interrupted after one table | next open finishes the rest; no scan in between | US3-3, FR-014 |
| Old store sends unsigned changes to an upgraded one; old store upgrades | refused first; after the upgrade its values arrive as resends and apply | US3-6, FR-015, FR-016 |
| A deletes, B updates later, sync over a relay that pulls by per-origin progress | both hold the whole row; A's older columns carry their original HLC and signature; no new HLC on B | US4-1, US4-2, US4-4, FR-017 to FR-020 |
| Resend reaches A before B's newer write | the resend carries the newer column and brings the whole row back; a delivery lacking a required cell stays held as an incomplete row | US4-3, US4-5, FR-019 |
| Third store edits another column concurrently | its edit wins everywhere | US4 independent test |
| Replay of the delete on B | no new resend entries | US4-7, FR-021 |
| Random sync model and convergence test with the test signer | converge in every scenario, every value verifies, no HLC without a write | SC-003, SC-006 |
| Bulk write of 10,000 rows × 10 columns | crate overhead at most 70% (constant-bytes provider vs signing off; see cost.md) | SC-005 |
| Application build names `NoopSignatureProvider` | does not compile without `test-support` | US5, FR-023 |
