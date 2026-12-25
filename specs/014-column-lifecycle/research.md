# Decisions

- **Finding dropped columns.** Compare the synced columns at both ends of a migration or write and
  follow the renames between them. This covers a table rebuild, which has no `DROP COLUMN`. A
  migration journal would not do: it stores a digest, and extensions do not use it.
- **Names.** The list matches exact names, as sync does. A column renamed to a `_no_sync` name left
  sync and counts as dropped. A renamed column does not: its old values are held as before.
- **Clock of a migration's update.** The previous clock with its time raised by one and its node
  kept. Every device computes the same clock for the same value, so equal results tie and nothing
  has to be exchanged. It also works while a store opens, when its device id is not known yet.
  A clock of the migrating device was rejected for both reasons.
- **Trigger, not a later pass.** Only the trigger sees which cells changed. A row in the crate's
  configuration marks a running migration; it is written and removed in the same transaction.
- **Triggers before migrations.** The first open with a new version runs consumer migrations before
  it renews triggers. The crate's own migration is pending exactly then, so triggers are renewed
  right after it. A table the new rules refuse keeps its old triggers until the usual check.
- **Delivery stamps.** Entries queued while no clock is available carry an empty stamp and get one
  before the transaction commits, or on open as soon as the clock exists. An interrupted open leaves
  them for the next one.
- **Delete log.** Moved at the rename statement itself, so swaps through a temporary name need no
  mapping. If a rebuild renames the old table away and drops it, the log returns to the first name.
- **Forwarding.** One own stamp per incoming delivery, so what arrived together leaves together.
  Only landed cells are queued; every landing raises a cell in the total order, so it ends.
- **Unknown signers.** A new cell of an unknown signer never joins a stored group. It sets a floor
  for its origin, which keeps it requested over interrupted pulls. Later groups still apply. A
  stored group of unknown cells only gives way to trusted cells. A mixed delivery that arrives
  first is held as a whole, as before, because it is one transaction.
- **Zero.** Normalise where SQLite values become JSON and in the signed bytes. The stored bits stay.
