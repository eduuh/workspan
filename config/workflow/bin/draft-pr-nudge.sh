#!/usr/bin/env bash
# draft-pr-nudge.sh — Claude SessionStart hook: tell the agent when its branch has no remote yet.
# The logic is `workspan hook draft-pr-nudge`; a binary without it runs the shell version instead.
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
"$ws" hook draft-pr-nudge </dev/null 2>/dev/null && exit 0
exec bash "$(dirname "$0")/draft-pr-nudge-legacy.sh"
