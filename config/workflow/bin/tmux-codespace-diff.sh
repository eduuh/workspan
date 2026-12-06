#!/bin/sh
# tmux-codespace-diff.sh [--base REF] [pane] — pick a Codespace SSH alias and open nvim Diffview in
# that remote checkout, against REF (default: the remote's origin/HEAD, else origin/main). Prints
# the three-dot stat first and stops on an empty committed diff.
set -eu

base=
if [ "${1:-}" = "--base" ]; then
  base=${2:?--base needs a ref}
  shift 2
fi
case "$base" in
  -*|*[!A-Za-z0-9_./-]*)
    echo "tmux-codespace-diff: invalid base ref" >&2
    exit 2
    ;;
esac

if [ "${1:-}" != "--popup" ]; then
  pane=${1:-${TMUX_PANE:-}}
  if [ -z "$pane" ]; then
    echo "tmux-codespace-diff: no tmux pane supplied" >&2
    exit 1
  fi
  path=$(tmux display-message -p -t "$pane" '#{pane_current_path}')
  script=$(readlink -f "$0")
  script_quoted=$(printf "'%s'" "$(printf '%s' "$script" | sed "s/'/'\\\\''/g")")
  exec tmux display-popup -EE -t "$pane" -w 97% -h 97% -d "$path" \
    "exec $script_quoted ${base:+--base $base} --popup"
fi

# Pick a host from ~/.ssh/config; cs-* aliases are listed first.
hosts=$(awk '/^Host /{for(i=2;i<=NF;i++) if($i !~ /[*?!]/) print $i}' "$HOME/.ssh/config" | sort -u)
list=$(printf '%s\n' "$hosts" | grep '^cs-' || true; printf '%s\n' "$hosts" | grep -v '^cs-' || true)
if command -v fzf >/dev/null 2>&1; then
  alias=$(printf '%s\n' "$list" | fzf --prompt='Codespace > ' --height=40% --reverse) || exit 1
else
  printf 'Codespace SSH alias: '
  IFS= read -r alias || exit 1
fi
case "$alias" in
  ''|-*|*[!A-Za-z0-9_.-]*)
    echo "tmux-codespace-diff: invalid SSH alias" >&2
    exit 2
    ;;
esac

repo=$(git rev-parse --show-toplevel)
default_path="/workspaces/$(basename "$repo")"
printf 'Remote repo path [%s]: ' "$default_path"
IFS= read -r remote_path || exit 1
remote_path=${remote_path:-$default_path}
remote_path_quoted=$(printf "'%s'" "$(printf '%s' "$remote_path" | sed "s/'/'\\\\''/g")")

exec ssh -tt "$alias" "cd -- $remote_path_quoted && \
  b=${base:-\$(git symbolic-ref --quiet --short refs/remotes/origin/HEAD || echo origin/main)} && \
  stat=\$(git diff --shortstat \"\$b...HEAD\") && \
  if [ -z \"\$stat\" ]; then echo \"no committed changes vs \$b...HEAD\"; git status --short; printf 'Enter to close'; read -r _; exit 0; fi && \
  echo \"\$b...HEAD: \$stat\" && \
  nvim -c \"DiffviewOpen \$(git merge-base \$b HEAD)\""
