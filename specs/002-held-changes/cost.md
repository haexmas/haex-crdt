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

## Feature branch

To be filled in by T033.
