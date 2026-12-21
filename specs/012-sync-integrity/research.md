# Decisions

- A later assignment and an out-of-order transfer can look identical. Defer uncertain
  collisions on established rows. Automatic merge requires a stable identity.
- SQLite can report either unique constraint first. Evaluate identity first so the final
  row owns the conflict. Only resolve opposite winners for disjoint claims on one pair.
  A lone incoming win may still be a transfer awaiting a release.
- Delivery timestamps identify groups, not completeness. Keep unseen held cells unless
  replacement was requested, verify them again and count the growth against the budget.
- SQLite equality under a nonbinary collation is insufficient for signed keys and delete
  matching. Refuse these keys rather than silently folding user identifiers. Key-only
  composite joins need an explicit data cell until the wire format can carry membership.
