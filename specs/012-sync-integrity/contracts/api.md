# Consumer contract

Apply and retry keep their existing signatures. Inspect held groups for an unresolved
assignment. Explicit refetch permits replacement.

Custom policies grant each kind of generated write by returning a signer from
`ApplyPolicy::local_signer(kind)`. The default returns `None`. The standard signature
policy supplies its provider for every kind. The three `LocalWriteKind` variants cover
clearing the admitted row (`UniqueClear`), clearing both rows of a crossed conflict
(`CrossedClear`) and merging rows with their references (`Merge`). A refused clear
leaves the attempted values intact for the constraint hook. Losing the signer during
a pending write aborts the transaction.

Setup diagnoses nonbinary primary keys and composite key-only tables. Migrate to stable
binary keys and add a tracked membership column before upgrading. Existing single-key-only
tables retain their historical behavior.
