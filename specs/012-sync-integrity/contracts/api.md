# Consumer contract

Apply and retry keep their existing signatures. Inspect held groups for an unresolved
assignment. Explicit refetch permits replacement. Automatic cross-row writes require an
authorizing policy and local signer. Custom policies opt in separately through
`ApplyPolicy::authorizes_crossed_clears` to clear the other row in a crossed conflict. Setup diagnoses nonbinary primary keys and composite
key-only tables. Migrate to stable binary keys and add a tracked membership column before
upgrading. Existing single-key-only tables retain their historical behavior.
