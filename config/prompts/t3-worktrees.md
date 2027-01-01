---
name: t3-worktrees
description: "Run T3 Code work in workspan worktrees and start its agents in tmux: lease a warm pool slot, bind a thread or spin up an agent, hand the slot back. Use when working in T3 Code and about to create a worktree, start an agent or a thread that needs its own checkout or branch, or add, clone or create a repo or project."
when: You are in T3 Code (the t3-code MCP tools are available) and new work needs its own worktree, a new repo or project is being set up, or a T3 thread's worktree is finished with.
keywords: [t3, t3 code, t3code, thread, new thread, worktree, worktrees, pool, slot, lease, existing_worktree, workspaceStrategy, create_worktree, return_worktree, spin_up_work, agent, tmux, warm, worktree_freshness, new repo, new project, clone, clone_repo, t3_project_create]
---
# T3 Code threads in workspan worktrees

Workspan owns the worktree, T3 Code owns the thread. A slot leased from workspan has its deps cached
and starts from the latest main; one T3 cuts itself under `~/.t3/worktrees` is cold and leased to
nobody. The tools named here without a `t3_` prefix are on the `workspan-orchestrator` MCP server.

## New repo

Workspan can only lease worktrees of a repo it cloned, so it clones and T3 registers the result. Never
`t3_project_clone`, nor `t3_project_create` without a `workspaceRoot`: both make a checkout workspan
does not manage.

1. **Clone.** `clone_repo` with the URL. It is safe to repeat: an existing clone is returned as is. For a
   repo that does not exist yet, confirm its name, owner and visibility with the user, create it with
   `gh repo create <owner>/<name> --private --add-readme` (it needs a first commit), then clone that.
2. **Register.** Unless `t3_project_list` already has it, `t3_project_create` with the repo name as
   `title` and the default branch's worktree from step 1 as `workspaceRoot`.
3. The workspan tools and skills are registered for the whole machine, so they work there already.
   Offer the `setup-workspan` skill for build commands and session capture; it writes files to the repo.

## Start an agent

When the user asks for an agent on a piece of work, `spin_up_work` with `repo`, `goal`, `branch` and
`agent: "claude"` (it defaults to copilot). It leases the worktree and opens the agent in a window of
the repo's tmux session. That agent is not a T3 thread: follow it with `list_agents` and steer it with
`send_to_agent`. Lease and bind a thread, below, when the user wants the conversation in T3 Code.
Helpers for your own task stay T3 subagents.

## Start a thread

1. **Lease.** `create_worktree` with `repo` (the name `workspan_repos` prints) and a descriptive
   `branch`. Pass `base` only when the work stacks on another branch. Asking again for the same branch
   returns the same directory. If the pool is full, report what the error says; use `cold: true` only
   when the user prefers that to returning a slot.
2. **Bind.** `t3_thread_launch` with the `projectId` of that repo (`t3_project_list`) and
   `workspaceStrategy: { type: "existing_worktree", worktreePath: <worktree>, branch: <branch> }`.
   Never `type: "worktree"`, which makes T3 cut its own. A new top-level thread still needs the user
   to have asked for one.
3. Give the user the thread's `link` and the branch.

Work across several repos: `create_workspace` instead of step 1, then bind the thread to the primary
repo's `worktree` and name the other paths in its message.

A running thread cannot move into a slot: `t3_worktree_handoff` always cuts T3's own worktree. If this
thread sits in the project's main checkout and needs a branch, offer to launch a bound thread. If it
is already in a worktree, wherever that is, stay there.

## Finish

Nobody returns the slot for you: whoever did the work does. Once the PR is merged, or the work is
abandoned, and its commits are pushed:

- **Your own worktree:** `return_worktree` with `when_idle: true`. It goes back within minutes of the
  last process leaving it. Leasing the branch again withdraws that.
- **One you leased for another thread:** first check with `t3_thread_list` that its thread is finished.
  Workspan refuses while an agent, terminal or dev server is running in it, but a thread that is idle
  with no process is invisible to it.

Never pass `force` to get past uncommitted changes without the user's word. Once a slot is returned its
path goes to another branch, so settle the thread that used it (`t3_thread_organize`, when asked) and
start later work in a new lease, never by resuming that thread.

## Warm

Repos in use are warmed on a schedule. Before a batch of work, `worktree_freshness` says when a repo was
last warmed and how far main has moved; `warm_worktrees` refreshes its free slots now.
