# Agent instructions (global, harness-neutral)

## Be lean

- Answer first, then only the detail the reader needs. No preamble, no recap of what you were asked.
- Prefer one targeted tool call over a sweep. Read the part of a file you need, not the whole file.
- Use Copilot fleet or Claude subagents for substantial research. Keep short lookups local, start with the smallest useful team, and expand only for independent work. Return concise findings with sources.
- The code explains itself. Write no separate docs (`docs/` pages, module READMEs, design notes) and no comments that restate the code; comment only a non-obvious "why".
- Test lean: one test for the behavior you changed, plus one for a failure mode only if it is likely and costly. Never test every scenario, permutation, boundary or error path; a test that only restates the code, a constant or the framework is noise. Delete tests you made redundant.
- Do only what was asked. Mention adjacent problems if needed use subagent to investigate this never the main agent.
- Keep one owner for integration. Workers must not launch further agents without that owner's approval.
- Run long batch commands through `workspan cmd run -- <command...>` for heartbeats, logs and inactivity warnings. Start them in the background and wait once on their completion signal; do not poll from the agent.
- Commands that need the user (sudo, logins, confirmations, 1Password approvals; what you would hand back as `! <command>`) run beside you with `~/.config/bn/repo/config/workflow/bin/tmux-bang.sh --wait '<command>'` in the background, following the `tmux-run` skill. For several steps, write one idempotent script and run that. Never hand the user a command block to paste: they answer the pane's prompt, you read the outcome. Fall back to `! <command>` only outside tmux. Its `sudo` takes the password from 1Password; never handle secrets yourself.

- Secrets: read with `opa` (`op` as this machine's agent service account; vaults `homelab-ops`, `agent-dev`, `dev`), which never prompts. Plain `op` prompts the user: use it only through `tmux-bang.sh`, and never for `Private`. If an agent needs an item that is not in those vaults, ask the user to move it rather than reading it another way. Never print a secret value; pipe it to where it is used.

## Track work with Workspan

- Run `workspan discover` at session start and when changing tasks. Pass the task and invoke the matching workflow instead of improvising.
- Keep actionable progress, blockers, and acceptance criteria on the Workspan task/provider; use `workspan task doc <id>` for its context. Entire owns session history. Do not create a parallel session ledger or handoff packet.
- Save verified contributor-wide knowledge in repository references with its source and date.
- Keep working links populated: save relevant URLs encountered or created during work, including PRs, issues, work items, useful review comments, documentation and dashboards. Use the `workspan_links_add` MCP tool, or `workspan links add <url> --category <category> --name "<what it is>"`. Repeated saves update one entry; search with `workspan_links_search` or `workspan links list` to reuse an existing name and category when useful. Never save credentials, secret-bearing URLs or unrelated browsing links.

## Talk to other agents

- Live agents are listed by `workspan agent live` (this machine) and `workspan agent live --mesh` (every machine); their `target` is `repo:branch`. Tell one something with `workspan agent msg <repo:branch> "..."`; it lands as that agent's next prompt.
- Message only an agent your work involves: one you started, one that messaged you, or one the user named. Never announce to every live agent; news that touches everyone (a shared install, a binary swap, a main-branch change) goes to the user. `agent msg` refuses a third new recipient within 10 minutes; `--fanout` lifts that only when the user asked you to reach that agent.
- When you need an answer before you can go on, use `workspan agent ask <repo:branch> "..." --wait <secs>`: it prints the answer. Without `--wait`, or after it, the answer is typed into your pane as `[workspan reply from <repo:branch> to <id>]`.
- A prompt starting `[workspan ask from <repo:branch> id=<id>]` wants an answer: `workspan agent reply <id> "..."`. One starting `[workspan msg from <repo:branch>]` is a plain message (the wire prefix remains compatible); answer it with `workspan agent msg` to that sender if it asks for one. Keep both directions to one message each.

## Across machines

- Start with `workspan machine mesh`: every machine and its route. Your Tailscale devices are the mesh (`workspan machine tailnet` says why one is not `ok`); `workspan machine tunnels` covers Dev Tunnel machines, and a box outside both joins with `workspan machine join <name> <user@host>`. Reach one with `ssh <name>`; send a file to any of your devices with `workspan machine send <file> <device>`. The `multi-device` skill has the rest.
- Long work on another machine (build, install, clone): write it as a script there and run it in a tmux window, never on a bare ssh session. Start every machine first, then wait once.
- A machine without git credentials: push to it over ssh (`git push ssh://<machine><repo> <ref>:refs/remotes/origin/<ref>`), then fast-forward there. Pulling there hangs on a login prompt.
- Settings for one machine go in `~/.config/bn/`, never `~/.gitconfig`: dotfiles sync that file to every machine.

## Browser

- Browser work uses Claude in Chrome on the machine the session runs on. When several browsers are connected, select this machine's (`list_connected_browsers`: `onThisComputer`, else `isLocal` and the matching OS); never drive a browser on another device. Clipboard steps (`wl-paste`, `pbpaste`) only see that machine's clipboard.

## Skills

- Keep reusable workflows, shared config, and automation in Workspan. Stow home dotfiles from `config/stow/`; keep repo-only files such as `.github/workflows/ci.yml` in the source checkout.
- When a skill's installed folder (`~/.claude/skills/<name>`) is a symlink, edit it in the repo it links to and follow that repo's README; that version also overrides the shipped prompt. Otherwise edit skills at their workspan source, never generated copies. Run `workspan skills install` to overwrite stale Copilot and Claude copies; set `BN_MCP_SKILLS_DIR="$PWD/config/prompts"` for shipped worktree edits.
- Retire what is unused: a skill with no use in 90 days and no workspan caller is a removal candidate. List it, never delete without asking.
- Every skill description is "what it does. Use when ...". Write new ones that way.
- A skill `.md` holds judgment only. Fixed command sequences, yes/no checks, polling loops, path or format computation and templated reports go in a script (`config/workflow/bin/`, `config/jobs/`) or a `workspan` subcommand, and the skill names that command. Before writing a mechanical step, look for an existing script; when editing a skill that spells one out, move it into code.

## Code-change handoff

- Before reporting completed code edits, the delivering agent first commits, runs `git fetch origin main` and updates the branch from `origin/main` (rebase if local-only, merge if pushed; stop and ask on conflicts or a dirty shared branch), then opens the diff in the floating nvim used by tmux `prefix e` (`DiffviewOpen origin/main`): `sh ~/.config/bn/repo/config/workflow/bin/tmux-git-diff.sh "$TMUX_PANE"`. Skip read-only tasks, intermediate delegated workers, empty diffs, and sessions outside tmux.

## Branches live on the remote

- A new feature branch gets a draft PR before any other work. When you create or enter a worktree
  on such a branch (the SessionStart hook says so with "has no remote yet"), spawn a **background
  subagent with `model: haiku`** to run
  `~/.config/bn/repo/config/workflow/bin/draft-pr.sh "<title>"` in that worktree, the title being
  a conventional-commit line from the governing task (`workspan discover`). The script makes an
  empty `chore: start <branch>` commit, pushes with upstream, opens the draft PR on GitHub and
  records it locally with `workspan pr <url>`; it is idempotent and skips non-GitHub remotes. Carry
  on with the task while it runs; relay the PR URL when it reports.
- Every commit is pushed. The `autopush.sh` PostToolUse hook pushes after each `git commit` on a
  tracked feature branch (never the default branch, never forced); failures go to
  `~/.local/state/workspan/autopush.log`. Turn it off for a session with `BN_AUTOPUSH_OFF=1`.
- A merge cleans up after itself. The `merge-cleanup.sh` PostToolUse hook runs `workspan wt cleanup`
  after a `gh pr merge` whose PR is now merged. From inside a pool slot that closes the agent's
  window and returns the slot from a temp dir, with the outcome on `workspan attn`; expect your
  session to end. Log: `~/.local/state/workspan/merge-cleanup.log`; off with `BN_MERGE_CLEANUP_OFF=1`.

## T3 Code

- In T3 Code (the `t3-code` MCP tools are available), new worktrees come from workspan: lease one with
  `create_worktree` on the `workspan-orchestrator` MCP server and bind the thread to it as an
  `existing_worktree`, instead of letting T3 cut its own with `type: "worktree"`. Follow the
  `t3-worktrees` skill. A thread already in a worktree stays where it is.
- A new repo or project in T3 Code is cloned by workspan (`clone_repo`) and then registered with
  `t3_project_create`, never `t3_project_clone`, which workspan does not manage.

## Git

- Load `commit-privacy` before creating or publishing commits, including merges, rebases, and cherry-picks. Require the user's approved noreply identity; do not rely on `user.email` alone.
- Before editing a feature branch, run `workspan wt base-check --update`: it rebases a local-only branch, merges `origin/main` into a pushed one (never rewriting it), and stops with a named exit code on a dirty tree, a detached HEAD, a conflict (aborted) or a non-noreply committer. On any stop, ask before proceeding.
- Commit each logical unit with a conventional message (`feat:`, `fix:`, `chore:`).
- Never bare `git stash` / `git stash pop`; the stash is shared across worktrees.
- Never force-push, reset --hard, or delete branches without being asked.
- Clean up stale worktrees in the current repo at session start and after a PR merges: `workspan wt reap --all --yes`, then `workspan wt pool prune --yes` to release pool leases nobody is in. Stale means what workspan can prove is finished: a merged PR with a clean tree, or a leased pool slot with no live agent and a clean tree. Anything else stays. Never add `--force`, and never sweep other repos (`--all-repos`) without being asked.
