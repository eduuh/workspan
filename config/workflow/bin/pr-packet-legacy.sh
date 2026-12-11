#!/bin/sh
# pr-packet-legacy.sh — the shell version, kept only as pr-packet.sh's fallback for a workspan binary
# that predates `workspan pr packet`. Delete once every machine runs a release that has it.
#
# title, base branch, body, and the three-dot stat of the checked-out tip against that base.
# The host defaults to the origin URL's. Read-only.
set -u

n=${1:?usage: pr-packet.sh <number> [github|ado]}
case "$n" in *[!0-9]*) echo "pr-packet: PR number must be digits" >&2; exit 2 ;; esac
host=${2:-}
if [ -z "$host" ] || [ "$host" = unknown ]; then
  case "$(git remote get-url origin 2>/dev/null)" in
    *github.com*) host=github ;;
    *dev.azure.com*|*visualstudio.com*) host=ado ;;
    *) echo "pr-packet: origin is neither GitHub nor Azure DevOps" >&2; exit 2 ;;
  esac
fi

case "$host" in
  github|GitHub)
    json=$(gh pr view "$n" --json title,body,baseRefName) || exit 1
    title=$(printf '%s' "$json" | jq -r .title)
    base=$(printf '%s' "$json" | jq -r .baseRefName)
    body=$(printf '%s' "$json" | jq -r '.body // ""')
    ;;
  ado|ADO|"Azure DevOps")
    json=$(az repos pr show --id "$n" --output json) || exit 1
    title=$(printf '%s' "$json" | jq -r .title)
    base=$(printf '%s' "$json" | jq -r '.targetRefName | sub("^refs/heads/"; "")')
    body=$(printf '%s' "$json" | jq -r '.description // ""')
    ;;
  *) echo "pr-packet: unknown host '$host'" >&2; exit 2 ;;
esac

printf 'title: %s\nbase:  %s\n\n' "$title" "$base"
printf '%s\n\n' "$body"
echo "--- origin/$base...HEAD"
git diff --stat "origin/$base...HEAD" 2>&1 | tail -n 40
