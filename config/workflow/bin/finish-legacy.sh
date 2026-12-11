#!/usr/bin/env bash
# finish-legacy.sh — the shell version, kept only as finish.sh's fallback for a workspan binary that
# predates `workspan agent finish`. Delete once every machine runs a release that has it.
#
#
#   finish.sh attn <id> "<one-line summary>"   attention item: with commits, PR + `attn done --link`;
#                                              without, `attn done --notes` only
#   finish.sh agent "<summary>" [--title T]     dispatched agent: PR + `agent done --pr`; refuses
#                                              without commits (non-PR finishes are a judgment call)
#
# Refuses uncommitted work: committing, and the message, are the agent's. The PR comes from
# draft-pr.sh (noreply gate, idempotent, GitHub only), so a branch that already has one keeps it.
set -euo pipefail

say() { printf 'finish: %s\n' "$*"; }
die() { say "$*" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)

kind=${1:-}; shift || true
case "$kind" in
  attn) id=${1:?usage: finish.sh attn <id> "<summary>"}; summary=${2:?summary required} ;;
  agent) summary=${1:?usage: finish.sh agent "<summary>" [--title T]}; shift ;;
  *) die "usage: finish.sh attn <id> \"<summary>\" | finish.sh agent \"<summary>\" [--title T]" ;;
esac
title=
if [ "$kind" = agent ] && [ "${1:-}" = --title ]; then title=${2:?--title needs text}; fi

[ -z "$(git status --porcelain)" ] || die "uncommitted changes — commit them (conventional message) first"

git fetch -q origin
base=$(git symbolic-ref --quiet --short refs/remotes/origin/HEAD 2>/dev/null || echo origin/main)
ahead=$(git rev-list --count "$base..HEAD")

if [ "$ahead" -eq 0 ]; then
  [ "$kind" = attn ] || die "no commits ahead of $base — use agent done --report-only or --failed"
  workspan attn done "$id" --notes "$summary"
  exit
fi

out=$("$here/draft-pr.sh" ${title:+"$title"}) || die "draft-pr.sh failed: $out"
url=$(printf '%s\n' "$out" | sed -n 's#^draft-pr: \(https://.*\)$#\1#p' | tail -n 1)
[ -n "$url" ] || die "no PR opened ($out) — open it by hand"
if git rev-parse --abbrev-ref '@{u}' >/dev/null 2>&1 && [ -n "$(git log --oneline '@{u}..HEAD')" ]; then
  git push -q
fi
say "$url"

if [ "$kind" = attn ]; then
  workspan attn done "$id" --link "$url" --notes "$summary"
else
  workspan agent done --summary "$summary" --pr "$url"
fi
