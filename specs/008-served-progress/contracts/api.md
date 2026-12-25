# Contract: `Database::served_progress`

```rust
impl Database {
    /// The progress to report to a peer this store serves: `progress()`,
    /// lowered per origin to just below the oldest group it holds from that
    /// origin and below its floor, groups the peer cannot get from this
    /// store yet.
    pub fn served_progress(&self) -> Result<ProgressVector>;
}
```

## Guarantees

- Read in one transaction with the held groups.
- Below the floor of an origin that has one: a group refused at its scope's limit is not in the tables either, and the
  stored progress can already lie beyond it when the pull that refused it asked from below a group fetched again.
- Equal to `progress()` for every origin without a held group or floor, and equal to it entirely when neither exists.
- Never names an origin `progress()` does not name, never above `progress()`.
- An origin whose oldest held group has an HLC with nothing below it (time 0) is left out.
- Has no side effect: it does not touch floors, held groups or the stored progress.

## Use

A consumer that serves a pull reads `served_progress()` instead of `progress()` before it scans its tables, sends only
cells up to it, and reports it as what it served. The puller passes it to `finish_pull` as before. The read and the scan
run under the same exclusion the consumer uses for its writes, so no group is held between them.

`progress()`, `begin_pull` and `finish_pull` keep their behaviour. Since spec 013, `begin_pull` keeps a floor as a
pending request until `finish_pull`, and the served progress stays below it like below a floor.
