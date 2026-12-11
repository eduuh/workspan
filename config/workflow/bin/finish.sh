#!/usr/bin/env bash
# finish.sh — the mechanical end of a code-changing task: push, find or open the PR, report done.
#
#   finish.sh attn <id> "<one-line summary>"   attention item: with commits, PR + `attn done --link`;
#                                              without, `attn done --notes` only
#   finish.sh agent "<summary>" [--title T]     dispatched agent: PR + `agent done --pr`
#
# The logic is `workspan agent finish`; a binary that predates it runs the shell version instead.
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
if "$ws" agent finish --help >/dev/null 2>&1; then
  case "${1:-}" in
    attn) exec "$ws" agent finish "${3:?summary required}" --attn "${2:?usage: finish.sh attn <id> \"<summary>\"}" ;;
    agent) shift; exec "$ws" agent finish "$@" ;;
  esac
fi
exec bash "$(dirname "$0")/finish-legacy.sh" "$@"
