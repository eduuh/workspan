#!/usr/bin/env bash
# merge-cleanup-legacy.sh — the shell version, kept only as merge-cleanup.sh's fallback for a workspan binary that
# predates `workspan hook merge-cleanup`. Delete once every machine runs a release that has it.
#
# merged worktree with `workspan wt cleanup`.
#
# In a pool slot that hands the slot back: the agent's window closes and the return runs from a
# temp dir once it has, with the outcome on the attention list (`workspan attn`). A conventional
# worktree is removed outright. Detached, so the hook stays inside its timeout and survives its own
# window closing. Off switch: BN_MERGE_CLEANUP_OFF=1.
set -u

[ "${BN_MERGE_CLEANUP_OFF:-}" = 1 ] && exit 0
command -v jq >/dev/null 2>&1 || exit 0

payload=$(cat)
cmd=$(printf '%s' "$payload" | jq -r '.tool_input.command // empty' 2>/dev/null)
case "$cmd" in *gh\ pr\ merge*) ;; *) exit 0 ;; esac

# The merge may have run after a `cd`; prefer that dir, else the session's cwd.
dir=$(printf '%s' "$cmd" | sed -nE 's/.*cd +([^ ;&|]+).*/\1/p' | head -1)
dir=${dir/#\~/$HOME}
[ -n "$dir" ] && [ -d "$dir" ] || dir=$(printf '%s' "$payload" | jq -r '.cwd // empty')
[ -n "$dir" ] && cd "$dir" 2>/dev/null || exit 0

# Only a branch whose own PR is now merged: `gh pr merge <n>` from elsewhere must not clean this one.
[ "$(gh pr view --json state -q .state 2>/dev/null)" = MERGED ] || exit 0

log="${XDG_STATE_HOME:-$HOME/.local/state}/workspan/merge-cleanup.log"
mkdir -p "$(dirname "$log")"
(
  printf '%s %s\n' "$(date -Is)" "$PWD"
  "$HOME/.config/bn/workspan" wt cleanup 2>&1
) </dev/null >>"$log" 2>&1 &
disown 2>/dev/null || true
exit 0
