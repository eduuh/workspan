#!/usr/bin/env bash
# guard-git.sh — deny destructive git commands from Copilot (preToolUse) and Claude (PreToolUse).
# The rules live in `workspan hook guard-git`, which always exits 0 with its decision as JSON. Any
# other exit means the binary is too old, missing or crashed, and the shell guard decides instead,
# so the guard never fails open and an old binary never blocks every command.
# Escape hatch: BN_GUARD_OFF=1 (workspan pool cleanup legitimately resets worktrees).
[ "${BN_GUARD_OFF:-}" = 1 ] && exit 0
payload=$(cat)
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
if out=$(printf '%s' "$payload" | "$ws" hook guard-git 2>/dev/null); then
  printf '%s' "$out"
  exit 0
fi
printf '%s' "$payload" | exec bash "$(dirname "$0")/guard-git-legacy.sh"
