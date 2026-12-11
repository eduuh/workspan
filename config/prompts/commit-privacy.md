---
name: commit-privacy
description: "Keep the user's private email out of Git commits by requiring their GitHub noreply address. Use before creating commits, merging, rebasing, cherry-picking, or publishing the user's commits."
when: Creating or publishing commits for the user, including operations that create commits indirectly.
keywords:
  [
    commit,
    git,
    email,
    privacy,
    noreply,
    author,
    committer,
    merge,
    rebase,
    cherry-pick,
    push,
  ]
---

Use `31909722+eduuh@users.noreply.github.com` for both author and committer email on
every new commit authored by the user. This is an agent workflow, not a Git hook:
it cannot block commits made outside the workflow.

`~/.config/bn/repo/config/workflow/bin/git-noreply` does the mechanical part:

1. Run every commit-creating command through it — `git-noreply commit ...`,
   `git-noreply merge ...`, `git-noreply cherry-pick ...`. It pins both emails with
   environment and `-c user.email`, and refuses a conflicting `--author`. Do not change
   global or shared repository settings instead. Keep names and required coauthor
   trailers; never copy the user's other addresses into messages, trailers, notes, or logs.
2. Before publishing, run `git-noreply check`. It compares the stored `%ae`/`%ce` of
   every unpublished commit and prints only short shas. On failure, stop: do not push,
   claim success, amend, or rewrite history without permission.
3. Rebases and cherry-picks can preserve old authors despite environment settings.
   Preserve other people's authorship; do not relabel their commits as the user's.
   If the user's existing commits contain another address, stop before publishing
   and ask permission for a scoped history repair. Never force-push automatically.
