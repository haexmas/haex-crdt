# Contract: `Database::served_progress`

```rust
impl Database {
    /// The progress to report to a peer this store serves: `progress()`,
    /// lowered per origin to just below the oldest group it holds from that
    /// origin, which the peer cannot get from this store yet.
    pub fn served_progress(&self) -> Result<ProgressVector>;
}
```

## Guarantees

- Read in one transaction with the held groups.
- Equal to `progress()` for every origin without a held group, and equal to it entirely when nothing is held.
- Never names an origin `progress()` does not name, never above `progress()`.
- An origin whose oldest held group has an HLC with nothing below it (time 0) is left out.
- Has no side effect: it does not touch floors, held groups or the stored progress.

## Use

A consumer that serves a pull reads `served_progress()` instead of `progress()` before it scans its tables, sends only
cells up to it, and reports it as what it served. The puller passes it to `finish_pull` as before.

`progress()`, `begin_pull` and `finish_pull` keep their behaviour.
