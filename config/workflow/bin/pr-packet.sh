#!/bin/sh
# pr-packet.sh <number> [github|ado] — the PR facts a reviewer starts from: title, base branch,
# body, and the three-dot stat against that base. The logic is `workspan pr packet`; a binary that
# predates it runs the shell version instead.
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
"$ws" pr-packet --help >/dev/null 2>&1 && exec "$ws" pr-packet "$@"
exec sh "$(dirname "$0")/pr-packet-legacy.sh" "$@"
