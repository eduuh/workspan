#!/usr/bin/env bash
# claude-statusline.sh — Claude Code statusLine: model and Git worktree identity, plus the model and
# context use on the tmux pane. The logic is `workspan hook statusline`; a binary without it exits
# non-zero, and the shell version runs instead.
payload=$(cat)
ws="$HOME/.config/bn/workspan"
[ -x "$ws" ] || ws=workspan
if out=$(printf '%s' "$payload" | "$ws" hook statusline 2>/dev/null); then
  printf '%s' "$out"
  exit 0
fi
printf '%s' "$payload" | exec bash "$(dirname "$0")/claude-statusline-legacy.sh"
