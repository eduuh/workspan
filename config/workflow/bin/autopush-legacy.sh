#!/usr/bin/env bash
# autopush-legacy.sh — the shell version, kept only as autopush.sh's fallback for a workspan binary that
# predates `workspan hook autopush`. Delete once every machine runs a release that has it.
#
#
# Pushes only a branch that already tracks an upstream (draft-pr.sh sets that up), never the
# repo's default branch, never with force or --no-verify. The push runs detached so the hook stays
# well inside its timeout; a failure (a pre-push gate, no network) is logged, not fatal:
#   ${XDG_STATE_HOME:-~/.local/state}/workspan/autopush.log
# Off switch: BN_AUTOPUSH_OFF=1.
set -u

[ "${BN_AUTOPUSH_OFF:-}" = 1 ] && exit 0
command -v jq >/dev/null 2>&1 || exit 0

payload=$(cat)
cmd=$(printf '%s' "$payload" | jq -r '.tool_input.command // empty' 2>/dev/null)
case "$cmd" in *git*commit*) ;; *) exit 0 ;; esac

# The commit may have run after a `cd` (or with -C); prefer that dir, else the session's cwd.
dir=$(printf '%s' "$cmd" | sed -nE 's/.*(cd|git -C) +([^ ;&|]+).*/\2/p' | head -1)
dir=${dir/#\~/$HOME}
[ -n "$dir" ] && [ -d "$dir" ] || dir=$(printf '%s' "$payload" | jq -r '.cwd // empty')
[ -n "$dir" ] && cd "$dir" 2>/dev/null || exit 0

branch=$(git symbolic-ref --quiet --short HEAD 2>/dev/null) || exit 0
upstream=$(git rev-parse --abbrev-ref '@{u}' 2>/dev/null) || exit 0
default=$(git symbolic-ref --quiet --short refs/remotes/origin/HEAD 2>/dev/null | sed 's#^origin/##')
case "$branch" in "${default:-main}" | main | master) exit 0 ;; esac
[ "$(git rev-list --count "$upstream..HEAD" 2>/dev/null)" -gt 0 ] || exit 0

log="${XDG_STATE_HOME:-$HOME/.local/state}/workspan/autopush.log"
mkdir -p "$(dirname "$log")"
# commit-privacy: never auto-publish a commit carrying a non-noreply address (GitHub origins).
# shellcheck source=noreply-gate.sh
. "$(dirname "$0")/noreply-gate.sh"
if ! why=$(noreply_gate 2>&1); then
  printf '%s SKIP %s %s: %s\n' "$(date -Is)" "$PWD" "$branch" "$why" >>"$log"
  exit 0
fi
(
  if out=$(git push -q 2>&1); then
    printf '%s ok   %s %s\n' "$(date -Is)" "$PWD" "$branch"
  else
    printf '%s FAIL %s %s: %s\n' "$(date -Is)" "$PWD" "$branch" "$out"
  fi >>"$log"
) </dev/null >/dev/null 2>&1 &
disown 2>/dev/null || true
exit 0
