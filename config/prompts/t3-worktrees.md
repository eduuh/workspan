---
name: t3-worktrees
description: "Run T3 Code threads in workspan worktrees: lease a warm pool slot, bind the thread to it, hand it back. Use when working in T3 Code and about to create a worktree, start a thread that needs its own checkout or branch, or add, clone or create a repo or project."
when: You are in T3 Code (the t3-code MCP tools are available) and new work needs its own worktree, a new repo or project is being set up, or a T3 thread's worktree is finished with.
keywords: [t3, t3 code, t3code, thread, new thread, worktree, worktrees, pool, slot, lease, existing_worktree, workspaceStrategy, create_worktree, return_worktree, new repo, new project, clone, clone_repo, t3_project_create]
---
# T3 Code threads in workspan worktrees

Workspan owns the worktree, T3 Code owns the thread. A slot leased from workspan has its deps cached
and is reclaimed when its PR merges; one T3 cuts itself under `~/.t3/worktrees` is cold and leased to
nobody. The `create_worktree` and `return_worktree` tools are on the `workspan-orchestrator` MCP server.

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

## Start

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

A merged PR normally returns the slot by itself. Return one by hand with `return_worktree` when the
work was abandoned or merged elsewhere, and only once:

- its commits are pushed, and
- no T3 thread is running in it. Workspan sees agents in tmux, not T3's, so it will not refuse: check
  with `t3_thread_list`.

Never pass `force` to get past uncommitted changes without the user's word. Once a slot is returned its
path goes to another branch, so settle the thread that used it (`t3_thread_organize`, when asked) and
start later work in a new lease, never by resuming that thread.
