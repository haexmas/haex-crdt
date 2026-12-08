# Cost of a bulk local write (SC-005)

Measured with `tests/sign_cost.rs`:

```sh
cargo test --release --test sign_cost -- --ignored --nocapture
```

One `Database::write` inserting 10,000 rows of 10 TEXT columns into a fresh
store; 15 runs on fresh stores. The figure is the fastest run, the median
beside it.

## Baseline: 0.6 code (commit 62ee37a, before any code of this feature)

12th Gen Intel Core i7-12800HX, 24 threads, Linux, release build, toolchain
of the dev shell, other load on the machine (load average 15 to 20). Three
back-to-back invocations:

| Invocation | Fastest | Median |
|---|---|---|
| 1 | 663 ms | 773 ms |
| 2 | 676 ms | 774 ms |
| 3 | 693 ms | 764 ms |

The invocations differ by about 4%, close to SC-005's 5%. T056 therefore
compares signing on and signing off alternately in one sitting, as spec 002
did for SC-003.

## Signing on against signing off (T056)

`signing_overhead` in `tests/sign_cost.rs`: the same write, 15 alternating
pairs in one invocation. One side signs through `ConstantBytes`, a provider
that returns the same 64 bytes for every column (provider time about
zero); the other side has signing switched off with the test-only
`disable_signing_for_cost_measurement`. Switched off, the triggers still
call `haex_sign_column`, which returns NULL at once, and nothing is signed
at commit.

```sh
cargo test --release --features test-support --test sign_cost signing_overhead -- --ignored --nocapture
```

Same machine, load average 4 to 6 (2026-12-08).

### Before optimizing

| | Fastest | Median |
|---|---|---|
| Signing off | 834 ms | 851 ms |
| Signing on | 1483 ms | 1508 ms |
| Overhead | +77.7% | +77.2% |

Where the time went, each part switched off in turn:

| Part | Cost |
|---|---|
| Recording pending columns in the trigger (canonical key per column) | about 110 ms |
| Reading the pending columns back and building the signed data | about 220 ms |
| Writing the signatures, one `UPDATE` per row | about 250 ms |

Signing inside the trigger instead (immediate mode, no second write per
row) still cost +50%; with 1-byte signatures the deferred path cost +37%.
About half of the overhead is the stored signatures themselves: 100,000
signatures of 64 bytes are 128 hex digits each in the row's signature map,
roughly three times the data of the rows written.

### After optimizing

- Pending columns are kept per row; the canonical key is built once per row,
  and the trigger hands over the primary-key values and the HLC, so the
  commit neither parses the key nor the row's HLC map.
- One provider call per transaction (research R3), statements cached.
- Values are still read back at commit, so a write with the triggers off
  in the same transaction cannot leave a signature over a stale value.

| Invocation | Off, fastest | On, fastest | Overhead fastest | Overhead median |
|---|---|---|---|---|
| 1 | 863 ms | 1339 ms | +55.2% | +58.6% |
| 2 | 869 ms | 1401 ms | +61.2% | +60.3% |
| 3 | 875 ms | 1385 ms | +58.2% | +56.3% |
| 1-byte signatures | 839 ms | 1100 ms | +31.1% | +26.0% |

### Against 0.6

The baseline code (commit cf5ccbc) measured in the same sitting: fastest
627 ms and 650 ms, medians 645 ms and 888 ms. With signing switched off the
current code takes about 860 ms, about 35% more than 0.6: the per-column
call of `haex_sign_column` in the triggers and the signature map they
build. A signed bulk write therefore costs about 2.1 times a 0.6 write,
before the provider's own time.

### Result

SC-005's original 5% is not reachable while a signature is stored as hex in
the row's signature map: storing the signatures alone costs more. The
operator chose to optimize and then set the criterion to the measured cost
(2026-12-08); SC-005 now allows 70% over signing switched off. Further
savings need a change of the trigger SQL (one call per row instead of per
column, with a new trigger version) or of the stored format of local
signatures (binary instead of hex in JSON).
