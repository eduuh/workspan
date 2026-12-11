---
name: stow-workflow
internal: true
description: "Close out active work without duplicating session history. Use before ending, resetting, compacting or handing off."
when: Before ending, resetting, compacting, or handing off a session.
keywords: [wrap, close out, stow, reset, compact, handoff, unfinished, knowledge]
---
1. **Check the work, not a session ledger.** Run
   `~/.config/bn/repo/config/workflow/bin/stow-check.sh`: it reports uncommitted files, commits on
   no remote, the plan's next open step, the governing task, and whether Entire capture works, and
   exits 1 when something blocks a reset. Then compare the completed work with its acceptance
   criteria. Entire owns the conversation and reasoning history; do not copy it into another
   handoff or memory file.
2. **Update actionable state.** Tick completed plan steps with `workspan plan check <n>`. Mark the assigned task
   done with `workspan task do <id>` only when its outcome is verified. Put remaining actions,
   concrete blockers, decisions needed to proceed, and the next step in its existing context
   document (`workspan task doc <id>` prints the path). For Forge-owned work, update the activity
   through its provider. Do not silently substitute a local file for an unavailable provider.
3. **Keep durable knowledge separate.** A verified contributor-wide fact belongs in the repo
   references with its source and date (`repo-reference`). A reusable workflow improvement goes
   through `workspan reflect`. Skip duplicates, guesses, secrets, and transient narration.
   Do not create skills, instruction files, or external issues without authorization.
4. **Never claim a reset is safe while `stow-check.sh` reports a `block`.** Report a capture
   failure honestly; a configured capture agent alone is not proof this session was saved. Do not
   enable capture, change its private destination, or upload history as a close-out side effect.
5. **Hand back the outcome.** State what changed, where unfinished work is recorded, and any
   capture gap. Record the PR on the task's existing context/provider as well as in working links.
   Do not create a second session transcript or serialized handoff packet.

## Keep working links populated

Ensure relevant URLs encountered or created during work are saved, including PRs, issues, work
items, useful review comments, documentation and dashboards. Use `workspan_links_add` through MCP
or `workspan links add`; repeated saves update one entry without duplicates. Reuse an existing
name and category when useful. Never save credentials, secret-bearing URLs or unrelated browsing.
