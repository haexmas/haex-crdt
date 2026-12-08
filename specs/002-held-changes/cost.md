# Cost of an apply call (SC-003)

Measured with `tests/apply_cost.rs`:

```sh
cargo test --release --features raw-connection --test apply_cost -- --ignored --nocapture
```

200 batches of 50 transaction groups each, every group one new row of three
cells, all of which apply; 15 runs on fresh target stores. The figure is the
fastest run's median time per call, the median of the run medians beside it.

## Baseline: 0.5 (commit c035cb0, before any code of this feature)

12th Gen Intel Core i7-12800HX, 24 threads, Linux, release build, toolchain
of the dev shell. Three back-to-back invocations:

| Invocation | Fastest run median | Median of run medians |
|---|---|---|
| 1 | 2.108 ms | 2.228 ms |
| 2 | 1.930 ms | 2.115 ms |
| 3 | 2.058 ms | 2.151 ms |

The invocations differ by up to 9% on this machine because of other load,
more than SC-003's 5%. T033 therefore measures the base commit and the
feature branch alternately, base, feature, base, feature, base, feature, in
one sitting, and compares the means of the three figures each.

## Feature branch (T033)

Base 9d37fb8 (the measurement on the 0.5 code) and the feature branch,
alternately, five pairs in one sitting; machine and build as above, with
other load on the machine (load average 8 to 10).

| Pair | Base fastest / median | Feature fastest / median |
|---|---|---|
| 1 | 1.553 / 1.563 ms | 1.590 / 1.597 ms |
| 2 | 1.551 / 1.560 ms | 1.587 / 1.594 ms |
| 3 | 1.540 / 1.550 ms | 1.584 / 1.588 ms |
| 4 | 1.554 / 1.559 ms | 1.588 / 1.596 ms |
| 5 | 1.546 / 1.552 ms | 1.578 / 1.582 ms |
| Mean | 1.549 / 1.557 ms | 1.585 / 1.591 ms |

**+2.4%** on the fastest runs, +2.2% on the medians: within SC-003's 5%.

The first measurement of the finished feature was about +10%. What it cost,
timed per step, and what was changed:

- `gather` looked up every group of the batch in the held store: now one
  query when nothing is held.
- The batch was copied three times (into the candidates, for the write, for
  the delete-log ids): now once, into the candidates; the write phases
  borrow the changes.
- The transaction groups were sorted twice: now grouped by index under the
  batch's own HLC strings and sorted once.
- The statements every call runs (held store check, progress, savepoint)
  are cached; the schema check reads each table once into a column set.

Tried and dropped: progress raised by one upsert comparing HLC times in
SQL, about 80 µs slower per call than reading and writing the row.
