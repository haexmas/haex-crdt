---
name: speckit-reuse-tasks
description: Check that the task list carries out the plan's Reuse section
compatibility: Requires spec-kit project structure with .specify/ directory
metadata:
  author: haexmas
  source: reuse:commands/speckit.reuse.tasks.md
---

# Check the tasks against the Reuse section

Runs after `/speckit-tasks`, and again before `/speckit-implement` and
`/speckit-taskstoissues`, because the session that wrote the tasks may have ended
before they were checked. `/speckit-reuse-plan` decided what is reused, extended
and new; neither planning nor task generation checks that the decision survived.

## User Input

```text
$ARGUMENTS
```

## Steps

1. **Read `## Reuse` in the feature's `plan.md`.** When there is no `tasks.md`,
   write nothing, name `/speckit-tasks` and end: there is nothing to check.

   When the section is missing, say so and stop: `/speckit-reuse-plan` has to run
   and the plan has to carry its result before the tasks can be trusted. For a
   feature planned before this check existed, the operator may waive it instead.
   Only when they say so, write `## Reuse` in `plan.md`, in place of an existing
   section, with the single line "Waived by the operator: <reason>". A section with that line passes every
   check below.

2. **Check every "Extended" entry against `tasks.md`.** There must be a task
   that extends the artifact and covers each caller the entry names, ordered
   before every task that depends on the extension. Where `plan.md` has a
   `## UI Building Blocks` section, its "Extended" entries count here too.

3. **Check for second versions.** No task may write a second implementation of
   an artifact listed as "Reused as it is" or "Extended". Every "New" one is
   created in the file its entry names. The entries of `## UI Building Blocks`
   count here too.

4. **Repair `tasks.md`** where a check fails, in its own format, and list what
   changed. Right after `/speckit-tasks` any task may be rewritten. Later the list
   may already be partly implemented or exported as issues, so leave the ID, text
   and mark of every existing task as they are and put missing work into added
   tasks with unused IDs. Stop for the operator instead when adding tasks cannot
   repair the list, for example because an existing task writes a second version,
   or when the failure shows that the decision itself is wrong. With their consent
   existing tasks may be rewritten too; say that an issue already exported for such
   a task keeps its old text until someone updates it.

5. **Mark a list that is not ready.** Whenever a step above stops, first write
   this line directly below the title of `tasks.md`, in place of an earlier one, so that no later session
   implements the tasks or turns them into issues:

   ```text
   > **BLOCKED**: the Reuse check is open (<reason>). Do not implement or export these tasks.
   ```

   Remove the line once every check passes. When its reason is a question to the
   operator, that takes their answer too, and `plan.md` has to reflect it. As long
   as the line stands, the check has stopped, even if no step above did.

   When this ran before `/speckit-implement` or `/speckit-taskstoissues`, a stop
   ends the turn: do not go on with the calling command, even though it expects to
   continue once this hook has finished.