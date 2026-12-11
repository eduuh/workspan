#!/usr/bin/env bash
# draft-pr.sh [title] — give the current branch a draft PR from minute one, and record it locally.
# The logic is `workspan pr draft`; a binary that predates it runs the shell version instead.
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
"$ws" pr-draft --help >/dev/null 2>&1 && exec "$ws" pr-draft "$@"
exec bash "$(dirname "$0")/draft-pr-legacy.sh" "$@"
