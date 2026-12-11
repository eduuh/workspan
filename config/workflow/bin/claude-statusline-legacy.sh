#!/usr/bin/env bash
# claude-statusline-legacy.sh — the shell version, kept only as claude-statusline.sh's fallback for
# a workspan binary that predates `workspan hook statusline`. Delete once every machine has it.
#
#
# Inside tmux it also copies the model and context use onto the calling pane (`@bn_model`,
# `@bn_ctx`), which the split-window pane border draws beside the agent state. A field the
# payload lacks is left empty, so the border just omits it.
set -u
model="" ctx=""
if command -v jq >/dev/null 2>&1; then
  IFS=$'\t' read -r model ctx < <(jq -r '[.model.display_name // "", (.context_window.used_percentage // "" | tostring | split(".")[0])] | @tsv' 2>/dev/null)
else
  cat >/dev/null
fi
if [ -n "${TMUX_PANE:-}" ]; then
  tmux set -p -t "$TMUX_PANE" @bn_model "$model" \; set -p -t "$TMUX_PANE" @bn_ctx "$ctx" 2>/dev/null || true
fi
repo=$(git rev-parse --show-toplevel 2>/dev/null || true)
branch=$(git branch --show-current 2>/dev/null || true)
printf '%s%s%s' "${model:+[$model] }" "$(basename "${repo:-$PWD}")" "${branch:+:$branch}"
