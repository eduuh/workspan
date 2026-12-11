#!/usr/bin/env bash
# autopush.sh — Claude PostToolUse hook: after a `git commit`, push it, so commits are always remote.
# The logic is `workspan hook autopush` (log: ${XDG_STATE_HOME:-~/.local/state}/workspan/autopush.log).
# A binary without it exits non-zero, and the shell version runs instead. Off: BN_AUTOPUSH_OFF=1.
[ "${BN_AUTOPUSH_OFF:-}" = 1 ] && exit 0
payload=$(cat)
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
printf '%s' "$payload" | "$ws" hook autopush 2>/dev/null && exit 0
printf '%s' "$payload" | exec bash "$(dirname "$0")/autopush-legacy.sh"
