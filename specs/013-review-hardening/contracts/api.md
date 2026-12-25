# Consumer contract

- Changes signed in the untyped BLOB format of versions before 0.5.0 are refused.
- Setup refuses a UNIQUE index over a generated column with the reason for expressions.
- Changes for a table name in another letter case are held for a missing table.
- Guarded SQL may not use names starting with `z_dirty_` for common table expressions or aliases,
  create objects on or named like crate tables, or create triggers that write them.
- `extract_table_names_from_*` report the tables of subqueries, joins and expressions and leave out
  common table expressions. The primary table stays first.
- `ApplyPolicy::on_constraint` receives the values as sent.
