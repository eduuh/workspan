#!/usr/bin/env bash
# draft-pr-nudge-legacy.sh — the shell version, kept only as draft-pr-nudge.sh's fallback for a workspan binary
# that predates its Rust port. Delete once every machine runs a release that has it.
#
#
# Local checks only (no network), so it is instant. Fires on a named, non-default branch of a
# GitHub repo with no upstream — a worktree nobody has published. Stdout becomes session context;
# AGENTS.md ("Branches live on the remote") says what to do with it. Detached pool slots at rest
# and default-branch checkouts are silent.
set -u
cd "${CLAUDE_PROJECT_DIR:-$PWD}" 2>/dev/null || exit 0
branch=$(git symbolic-ref --quiet --short HEAD 2>/dev/null) || exit 0
default=$(git symbolic-ref --quiet --short refs/remotes/origin/HEAD 2>/dev/null | sed 's#^origin/##')
case "$branch" in "${default:-main}" | main | master) exit 0 ;; esac
case "$(git remote get-url origin 2>/dev/null)" in *github.com*) ;; *) exit 0 ;; esac
git rev-parse --abbrev-ref '@{u}' >/dev/null 2>&1 && exit 0
echo "[workspan] Branch '$branch' has no remote yet. Before other work, spawn a background Haiku subagent to open its draft PR (AGENTS.md: Branches live on the remote)."
