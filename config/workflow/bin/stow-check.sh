#!/bin/sh
# stow-check.sh — is this worktree safe to reset, compact or hand off? One `ok`/`info`/`block` line
# per check, exit 1 when anything blocks. The logic is `workspan wt stow-check`; a binary that
# predates it runs the shell version instead.
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
"$ws" wt stow-check --help >/dev/null 2>&1 && exec "$ws" wt stow-check "$@"
exec sh "$(dirname "$0")/stow-check-legacy.sh" "$@"
