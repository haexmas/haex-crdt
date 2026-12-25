# Decisions

- **Older BLOB signatures.** Their signed bytes equal those of the base64 text, so no check can
  tell them apart; restricting them to BLOB columns leaves text in such columns open. Only
  versions before 0.5.0 wrote them, and the 0.6 upgrade signed local values again. They are
  refused.
- **Collisions caused by a merge.** The rewrite does not state a new claim, it moves an old one.
  Compare both claims by the clocks they had before the rewrite, so that every store picks the
  same winner. A `_merge` index merges the rows, a nullable index clears the older claim and
  records a conflict.
- **Failed statements.** An error does not mean that SQLite undid the statement (`OR FAIL`, a row
  mapper on `RETURNING`). A savepoint per statement would cost every write, against specs 006 and
  009. Decide on the failure path from the stored clock instead.
- **Interrupted pulls.** Keeping the floor would stop newer progress, and lowering stored progress
  breaks spec 008. Keep the open request in a column of its own until a pull completes.
- **Guarded triggers.** SQLite authorizes a body when it runs, not when it is created. Refuse what
  the crate promises to protect; other tables remain the consumer's decision.
- **Generated columns.** Their claim has no clock of its own. Refuse them like expressions.
