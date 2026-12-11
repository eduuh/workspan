---
name: attention-completion
internal: true
description: Worktree attention execution and completion envelope
arguments:
  - { name: id, description: Attention item id., required: true }
  - { name: prompt, description: Attention task prompt., required: true }
---
Read the supplied attention packet and the governing task's context before editing.

Task:

{{prompt}}

When work is complete:

- If code changed, commit it with a conventional message.
- Then run `~/.config/bn/repo/config/workflow/bin/finish.sh attn {{id}} "<one-line summary>"`. With
  commits it pushes, opens or finds the draft PR and marks the item done with its link; without, it
  marks it done with the summary only.

Do not run `workspan attn ack`, do not merge the PR, and do not close the human review gate.
