---
id: review-workflow-clarifications
kind: constitution_fragment
atom_source: haex-crdt
modality: MUST
tags: [review, workflow, ledger]
---
The repository's review ledger applies these implementation details in addition to the adopted review-discipline fragments. A finding has a stable, unique `key` for the problem and an `anchor` for source location; different findings may share an anchor. `reconcile` reports missing anchors for inspection and does not mark findings fixed. After checking the code, a reviewer may run `fix`; a resolved thread may settle only the finding currently linked to it. When a fixed finding reappears, clear its old thread link and post the regression in a new thread, so an earlier resolution cannot dismiss it. An operator-authorized `still_open` finding with no linked thread may be posted; one with a linked thread is not posted again.

Before recording findings, the ledger includes untracked files in its clean-tree check, validates the JSON shape, and reads stdin before acquiring a per-scope lock. It holds that lock across loading and saving changes, then verifies that the selected scope and reviewed commit have not moved before writing the ledger.

When reviewing a branch stacked on another unmerged branch, use the parent of the branch's first commit as the diff base, so the first commit is included. If an authorized push fails because the active GitHub account lacks permission, follow the repository's account-retry rule with the other already logged-in accounts before stopping; other failures stop immediately, and local integration is never a fallback.
