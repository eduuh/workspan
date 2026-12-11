#!/usr/bin/env bash
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" XDG_STATE_HOME="$tmp/state" XDG_CACHE_HOME="$tmp/cache"
export XDG_CONFIG_HOME="$tmp/config" WT_ROOT="$tmp/projects" TMPDIR="$tmp/temp"
export PREVIEW_SPY_LOG="$tmp/spy-log"
mkdir -p "$HOME" "$TMPDIR" "$tmp/spies"
printf 'user configuration\n' > "$HOME/.tmux.conf"
for command in git curl gh sudo apt-get brew npm npx uv workspan systemctl launchctl; do
  printf '#!/bin/sh\necho forbidden >> "$PREVIEW_SPY_LOG"\nexit 91\n' > "$tmp/spies/$command"
  chmod +x "$tmp/spies/$command"
done
export PATH="$tmp/spies:$PATH"
snapshot() {
  find "$HOME" "$TMPDIR" -printf '%p %y %m %T@ %l\n'
  find "$HOME" "$TMPDIR" -type f -exec sha256sum {} \;
  for path in "$XDG_STATE_HOME" "$XDG_CACHE_HOME" "$XDG_CONFIG_HOME" "$WT_ROOT"; do
    [ ! -e "$path" ] || { echo "unexpected write: $path" >&2; return 1; }
  done
}
before=$(snapshot)
bash "$repo/install.sh" --preview --components tmux-config,dotfiles > "$tmp/report"
grep -q "$HOME/.tmux.conf" "$tmp/report"
grep -q 'offline, no changes made' "$tmp/report"
[ "$before" = "$(snapshot)" ]
set +e
bash -s -- --preview --core < "$repo/install.sh" > "$tmp/piped" 2>&1
status=$?
set -e
[ "$status" = 2 ]
[ "$before" = "$(snapshot)" ]
if command -v jq >/dev/null 2>&1; then
  bash "$repo/install.sh" --preview --json --components tmux-config > "$tmp/a"
  bash "$repo/install.sh" --preview --json --components tmux-config > "$tmp/b"
  cmp "$tmp/a" "$tmp/b"
  jq -e '.schema_version == 1 and .operations[0].component == "tmux-config"' "$tmp/a" >/dev/null
fi
if bash "$repo/install.sh" --preview --components invalid > /dev/null 2>&1; then
  echo "invalid selection accepted" >&2; exit 1
fi
if bash "$repo/install.sh" --components 'binaries links' > /dev/null 2>&1; then
  echo "malformed selection accepted" >&2; exit 1
fi
[ "$before" = "$(snapshot)" ]
mkdir "$tmp/minimal"
for command in dirname find; do ln -s "$(command -v "$command")" "$tmp/minimal/$command"; done
PATH="$tmp/minimal" /bin/bash "$repo/install.sh" --preview --components tmux-config > "$tmp/minimal-human"
if PATH="$tmp/minimal" /bin/bash "$repo/install.sh" --preview --json --components tmux-config > "$tmp/minimal-json" 2>&1; then
  echo "JSON preview silently accepted missing renderer" >&2; exit 1
fi
[ ! -e "$PREVIEW_SPY_LOG" ]
[ "$before" = "$(snapshot)" ]
echo "check-install-preview: ok"
