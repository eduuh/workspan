---
name: start-session
description: "Orient on the current task, worktree, and captured session history. Use first when starting, resuming or picking up work."
when: Beginning a work session or picking up a branch — first thing, before you start coding.
keywords: [start-session, status review, task, entire, start, begin, session, kick off, pick up, resume, get going, focus]
arguments:
  - { name: focus, description: Optional area to focus this session on, required: false }
---
1. Run `~/.config/bn/repo/config/workflow/bin/orient.sh "{{focus}}"`. It prints `workspan discover`
   for the focus, git status, how far behind the base the branch is, the governing task's context
   document, this repo's open tasks, and the active plan's next step. Read it; do not claim or
   create a task merely to orient.
2. If the branch is behind and you are about to edit it, run `workspan wt base-check --update`.
3. Use the resumed conversation or Entire's captured session history for prior reasoning.
   Do not reconstruct a parallel session log. If needed history is unavailable, state the gap.
4. Summarize the goal, blockers, and first concrete action in 1-2 lines. Prioritize the supplied
   focus; otherwise use the assigned task. Ask before selecting unrelated work.
5. Keep actionable state on the task and acceptance checklist as work happens. Mark a task done
   with `workspan task do <id>` only when its criteria are met; whole-session history belongs to
   Entire, not to the task document.

Listings show only the repo you are in. When the user asks for cross-project status, use
`workspan task --all --repo=all`, `workspan agent live`, and `workspan next --repo all`.
For the day's priorities use `morning`.
