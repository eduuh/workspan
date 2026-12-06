---
name: worktree-sweep
description: "Sweep stale worktrees, pool slots and leftover tmux windows, reclaiming only what is provably finished. Use when disk space or tmux windows pile up."
when: Worktrees, pool slots or tmux windows have piled up — merged branches still checked out, leaked leases, dead agent scratch dirs, a session full of finished cron windows — and you want the disposable ones gone without losing work.
keywords: [worktree, worktrees, stale, sweep, cleanup, reap, prune, reclaim, pool, slot, tmux, session, window, leftover, garbage collect, gc, disk, wt]
arguments:
  - { name: scope, description: "Repo to sweep. Omit for the current repo; `all` requires an explicit request to sweep every repo.", required: false }
  - { name: dry_run, description: "If set (true/yes/1), classify and report only — remove nothing.", required: false }
---
One rule decides every call: **a worktree is disposable only when its work is provably somewhere
else** — merged into main, pushed to a PR, or captured in the assigned task's research artifact. Uncommitted changes and
unpushed commits are not somewhere else. Where the evidence is missing, you keep the worktree and
say why. A sweep that loses an hour of someone's work is worse than no sweep at all.

The scheduled `wt-cleanup` cron only reclaims worktrees whose PR is confirmed merged. Do not
invoke cleanup that automatically commits dirty work; preserve it for its owner. Everything else, including
`fleet-reap`, stays **manual on purpose** so automated reclamation can never kill a session or
remove unmerged work out from under someone. You are that manual pass. Do not propose a cron for
`fleet-reap`.

Scope: `{{scope}}` — a repo name, empty for the current repo, or explicitly requested `all` for
every repo. Outside a repo, require a named scope before removal; do not infer `all`.
Dry-run: if `{{dry_run}}` is truthy (`true`/`yes`/`1`), do step 1 and stop before anything
removes. Confirm any expansion beyond the requested repo before acting.

## 1. Dry run

From the chosen repo's worktree:

    workspan wt sweep --windows

It runs the reclaimers in their safe order as dry runs: `wt reap --all` (merged and leaked
worktrees), `wt pool prune` (leaked leases, over-size and orphaned slots), and lists stale tmux
windows in this repo's session. Each reclaimer refuses on its own anything dirty, leased, in use,
with an open PR, no PR, or an `UNKNOWN` PR state. The window pass never touches an attached
session, `planning`, a `main` window, or a window running anything but a shell.

`workspan wt status --all --pr` adds the merged-but-dirty (`stuck`) worktrees, which the sweep keeps
and you hand back in step 6. `workspan agent live --json` shows live agents: anything they hold is
off limits even if a dry run lists it.

Explicitly authorized `all` scope: run the sweep once per chosen repo. It refuses to run outside a
repo. Unknown ownership means keep. Classify on the evidence printed, never on a directory's name
or age: a branch untouched for a month with an open PR is someone's parked work.

If `{{dry_run}}` is truthy, stop here and report.

## 2. Apply

    workspan wt sweep --windows --apply

Read its output section by section. Two outcomes look like errors and are not:

- `skip <name> — removal failed` after reap on a merged worktree means the tree was dirty and the
  gate refused it. Do **not** re-run with `--force`; route that worktree to step 6.
- A pool slot still there after prune is an in-size warm slot. That is the pool, kept.

Never reach for `workspan wt cleanup --force`, `workspan wt pool destroy --include-dirty`, or `git worktree
remove --force` on a dirty tree to make a stubborn worktree go away. Those flags discard
uncommitted work, and a worktree that resists removal is usually holding the reason.

## 3. Orphaned agents

For one named orphaned agent (in `workspan agent live` with no window, or its worktree or PR is
gone), use `workspan agent kill <repo>:<branch>`, which also frees its pool slot. `workspan run
fleet-reap` is machine-wide and **acts** without a dry run: use it only with explicit machine-wide
cleanup approval, never for a repo-local sweep.

## 4. What the sweep leaves to you

- **Finished cron windows** in the `machine` session are listed (`finished cron`), never closed:
  that is machine-wide. With explicit approval, kill them by id, one at a time (`tmux kill-window -t
  @<id>`); never `kill-session` on `machine`. They come back because nothing collects them, which
  is a bug in the job that spawns them: file it with `workspan task add`.
- **An empty repo session** (every worktree reclaimed, nothing attached, only idle shells):
  `workspan agent kill-repo <repo>` drops one and is deliberately blunt. Prefer leaving a session
  alone when in doubt.

## 5. Leaked agent scratch worktrees

`workspan pipeline investigate` cuts a detached worktree at
`<worktree-root>/<repo>/.agent-<branch>-<token>` and removes it from the same shell command when the
sub-agent exits. Kill the window, reboot the host, or crash the agent and that removal never runs.

`workspan wt sweep --apply` (through reap) collects the empty ones for you: it removes a scratch checkout only when nothing is in
it, nothing is uncommitted, no commit exists on a remote nowhere else, and it is over a day old.
You do not have to do that by hand.

What it will **not** do is remove one holding work, and that is the case worth your attention. When
reap prints

```
hold <name> — leaked scratch worktree with dirty/unpushed work in it
```

a sub-agent died with output that reached neither a note nor a branch, and that output exists on
this disk only. Do not delete it. Look at what is there:

```
git -C <path> status
git -C <path> log --oneline HEAD --not --remotes
```

Preserve the checkout and report its contents to the owner. Commit or relocate work only with
explicit authorization, confirmed ownership, and applicable `commit-privacy` requirements.
With that approval, copy the findings into the note the sub-agent was
investigating for — and let the next sweep collect the empty checkout. Report it either way: a
recurring hold means a pipeline stage is losing work, which is a bug worth a task, not a chore.

## 6. Report

State plainly:

- **Reclaimed** — each worktree and slot removed, with the evidence that made it safe.
- **Kept** — each candidate you did not remove and the specific reason (dirty, open PR, live agent,
  unknown PR state). Kept is a result, not a failure.
- **Yours to finish** — every merged-but-dirty worktree, by path and change count, with the command
  that resolves it (`git -C <path> status`, then commit, stash, or `workspan wt cleanup <path> --force`
  once you have read the diff). Do not make that call for the user.
- **Slots handed back** — how many pool slots returned to warm, since that is what the next
  `workspan dispatch` actually consumes.
- **Windows closed** — how many, and of which kind. A large finished-cron count is a finding, not
  an achievement: it means the number will be just as large next week.

If the sweep turned up a leak class nothing collects automatically, record it once with
`workspan ref append conventions --repo --section gotchas "<fact> (source, date)"`, and if it is worth fixing in workspan itself file it with `workspan task add` rather than
sweeping it by hand every week.
