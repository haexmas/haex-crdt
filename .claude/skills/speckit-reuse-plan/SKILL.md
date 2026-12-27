---
name: speckit-reuse-plan
description: Name the existing code a feature reuses, extends or adds, before planning
compatibility: Requires spec-kit project structure with .specify/ directory
metadata:
  author: haexmas
  source: reuse:commands/speckit.reuse.plan.md
---

# Match the feature against existing code

Runs before `/speckit-plan`. Its result is a list the plan must contain.

The decision to reuse is cheapest here: nothing has been written yet, and the
operator sees it. Made later, one function at a time, it is made dozens of
times per feature and mostly in favour of writing something new.

## User Input

```text
$ARGUMENTS
```

## Steps

1. **List what the feature needs.** Read the specification of the current
   feature and write down the named pieces of code it will take: functions,
   types, modules, services, stores, commands, endpoints, queries, styles.
   Name each by what it does, not by a file it might go into.

   Leave out user-interface building blocks when a `## UI Building Blocks`
   list already exists in this session; that list covers them.

2. **Look for each of them in the code.**
   - Where the project has a code graph (`graphify-out/graph.json`), ask it by
     purpose and by likely name: `graphify query "<what it does>"`,
     `graphify explain <symbol>`.
   - Otherwise, and for anything the graph does not answer, search the text
     for the words of the domain and for the names such code usually has.
   - Read every candidate. One that is unexported, unfinished or only used in
     one place is still a candidate.

3. **Sort every needed piece into one of three lists.**

   - **Reused as it is**: the existing artifact and its location
     (`file:line`).
   - **Extended**: the existing artifact, its location, what it gains (a
     parameter, a case, a variant) and which of its callers that touches.
     When an existing artifact covers most of the need, this is the answer:
     extend it or draw the shared part out of it. Do not write a second one
     beside it that differs slightly.
   - **New**: what it is, the candidates that were looked at and why none of
     them can be extended, and the file it will live in. When the feature is
     already partly implemented, the code its own tasks wrote belongs here.

4. **Place what is new.** Name the file for every "New" and every "Extended"
   entry. When that file already holds more than one responsibility, or is
   close to the project's size limit for a source file, plan the new file or
   the split now instead of growing it.

5. **Stop for the operator** when a candidate is neither clearly the same
   thing nor clearly something else, or when extending it would change
   behaviour its other callers rely on. State the candidate, the difference
   and the options; do not pick one. The plan is not written until the operator
   has answered: end the turn here, even though the calling command expects to
   continue once this hook has finished.

6. **Hand over to the plan.** Output the three lists under the heading
   `## Reuse`. The plan written next MUST contain this section unchanged, and
   its tasks MUST make every "Extended" change, with its callers, before the
   code that depends on it. When the feature already has a `plan.md` and this
   command was run by itself, write the section into that file, in place of an
   existing one.

   When the feature needs no code that could exist already (a configuration
   value, a text change), output `## Reuse` with the single line
   "Nothing to match: this feature adds no named code." and stop.