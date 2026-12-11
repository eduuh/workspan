#!/usr/bin/env bash
# merge-cleanup.sh — Claude PostToolUse hook: after a `gh pr merge` whose own PR is now merged, run
# `workspan wt cleanup` detached. The logic is `workspan hook merge-cleanup`; a binary without it
# exits non-zero, and the shell version runs instead. Off: BN_MERGE_CLEANUP_OFF=1.
[ "${BN_MERGE_CLEANUP_OFF:-}" = 1 ] && exit 0
payload=$(cat)
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
printf '%s' "$payload" | "$ws" hook merge-cleanup 2>/dev/null && exit 0
printf '%s' "$payload" | exec bash "$(dirname "$0")/merge-cleanup-legacy.sh"
