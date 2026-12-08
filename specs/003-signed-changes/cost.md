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
