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
  The clock service leaves 1024 ticks free after every timestamp it issues, so a device's next write
  never gets the clock of a migrated value, even while its wall clock lags behind.
- **Trigger, not a later pass.** Only the trigger sees which cells changed. Its extra work
  made every ordinary `UPDATE` about 70 % slower, so the ordinary trigger stays as it was. A migration's first writing statement installs triggers with that work on all synced
  tables, and its end puts the ordinary ones back, in the same transaction. A row in the crate's
  configuration tells triggers created meanwhile which kind to be.
- **No new trigger version.** The first open with a new version runs consumer migrations before it
  renews triggers; the migration installs its own, whatever an earlier version left.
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
  The upgrade signs a value again only if its signature is valid for the spelling with the sign.
