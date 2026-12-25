---
name: speckit-reuse-tasks
description: Check that the task list carries out the plan's Reuse section
compatibility: Requires spec-kit project structure with .specify/ directory
metadata:
  author: haexmas
  source: reuse:commands/speckit.reuse.tasks.md
---

# Check the tasks against the Reuse section

Runs after `/speckit-tasks`. `/speckit-reuse-plan` decided what is reused,
extended and new; neither planning nor task generation checks that the decision
survived.

## User Input

```text
$ARGUMENTS
```

## Steps

1. **Read `## Reuse` in the feature's `plan.md`.** When the section is missing,
   say so and stop: `/speckit-reuse-plan` has to run and the plan has to carry
   its result before the tasks can be trusted.

2. **Check every "Extended" entry against `tasks.md`.** There must be a task
   that extends the artifact and covers each caller the entry names, ordered
   before every task that depends on the extension.

3. **Check for second versions.** No task may write a second implementation of
   an artifact listed as "Reused as it is" or "Extended". Every "New" one is
   created in the file its entry names.

4. **Repair `tasks.md`** where a check fails, in its own format, and list what
   changed. When the failure shows that the decision itself is wrong, stop for
   the operator instead.

5. **Mark a list that is not ready.** Whenever a step above stops, first write
   this line directly below the title of `tasks.md`, so that no later session
   implements the tasks or turns them into issues:

   ```text
   > **BLOCKED**: the Reuse check is open (<reason>). Do not implement or export these tasks.
   ```

   Remove the line once every check passes.