#!/usr/bin/env bash
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d "$repo/.install-fixture.XXXXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" XDG_STATE_HOME="$tmp/state" XDG_CACHE_HOME="$tmp/cache"
export BN_HOME="$HOME/.bn"
export BN_CONFIG_DIR="$BN_HOME/config" BN_BIN_DIR="$BN_HOME/bin"
export BN_INSTALL_TARGET_DIR="$tmp/build" BN_INSTALL_PROFILE=local
mkdir -p "$HOME" "$tmp/build/local" "$tmp/spies"
for bin in workspan workspan-mcp; do
  printf '#!/bin/sh\necho "fixture %s"\n' "$bin" > "$tmp/build/local/$bin"
  chmod +x "$tmp/build/local/$bin"
done
for command in curl gh sudo apt-get brew npm npx uv systemctl launchctl; do
  printf '#!/bin/sh\necho forbidden >&2\nexit 91\n' > "$tmp/spies/$command"
  chmod +x "$tmp/spies/$command"
done
export PATH="$tmp/spies:$PATH"
apply() {
  bash "$repo/install.sh" "$@" > "$tmp/out" 2>&1 || { cat "$tmp/out" >&2; return 1; }
  receipt=$(sed -n 's/^Installation receipt: //p' "$tmp/out")
  [ -n "$receipt" ]
}
mkdir "$tmp/forbidden-renderers"
export RECEIPT_RENDERER_LOG="$tmp/renderer-log"
for command in jq python3; do
  printf '#!/bin/sh\necho forbidden >> "$RECEIPT_RENDERER_LOG"\nexit 91\n' > "$tmp/forbidden-renderers/$command"
  chmod +x "$tmp/forbidden-renderers/$command"
done
PATH="$tmp/forbidden-renderers:$PATH" apply --from-build --components binaries,tmux-config
[ ! -e "$RECEIPT_RENDERER_LOG" ]
first="$receipt"
[ -x "$BN_BIN_DIR/workspan" ] && [ -L "$HOME/.tmux.conf" ]
[ ! -e "$BN_CONFIG_DIR/repo" ] && [ ! -e "$BN_CONFIG_DIR/jobs" ]
receipt_dir="$XDG_STATE_HOME/workspan/installations/$first"
receipt_store=$(dirname "$receipt_dir")
case "$(stat -c %a "$receipt_dir")" in 700|2700) ;; *) echo "receipt is not private" >&2; exit 1 ;; esac
for exposed in "$receipt_store" "$receipt_dir"; do
  chmod 750 "$exposed"
  if bash "$repo/install.sh" --undo "$first" --preview > /dev/null 2>&1; then
    echo "group-readable receipt path accepted: $exposed" >&2; exit 1
  fi
  chmod 700 "$exposed"
done
# Directories under a setgid home inherit the bit (2700), and GNU chmod 700 does not clear it.
# Everything below runs against such a store: undo reads the receipt, later installs reuse the store.
chmod g+s "$receipt_store" "$receipt_dir"
[ "$(stat -c %a "$receipt_store")" = 2700 ] && [ "$(stat -c %a "$receipt_dir")" = 2700 ]
[ -z "$(find "$receipt_dir" -type f ! -perm 600 -print)" ]
before=$(find "$XDG_STATE_HOME" -type f -exec sha256sum {} \;)
if command -v jq >/dev/null 2>&1; then
  bash "$repo/install.sh" --undo "$first" --preview --json > "$tmp/undo-preview"
  jq -e '.schema_version == 1 and (.operations | all(.eligible))' "$tmp/undo-preview" >/dev/null
else
  bash "$repo/install.sh" --undo "$first" --preview > "$tmp/undo-preview"
fi
[ "$before" = "$(find "$XDG_STATE_HOME" -type f -exec sha256sum {} \;)" ]
mkdir "$XDG_STATE_HOME/workspan/installations/lock"
printf '%s\n' "$$" > "$XDG_STATE_HOME/workspan/installations/lock/pid"
if bash "$repo/install.sh" --undo "$first" > /dev/null 2>&1; then
  echo "active installer lock ignored" >&2; exit 1
fi
rm "$XDG_STATE_HOME/workspan/installations/lock/pid"
rmdir "$XDG_STATE_HOME/workspan/installations/lock"
[ "$(cat "$receipt_dir/status")" = complete ]
printf 'later user edit\n' > "$HOME/replacement"
rm "$HOME/.tmux.conf"
mv "$HOME/replacement" "$HOME/.tmux.conf"
set +e
bash "$repo/install.sh" --undo "$first" > "$tmp/undo" 2>&1
status=$?
set -e
[ "$status" = 2 ]
[ "$(cat "$HOME/.tmux.conf")" = 'later user edit' ]
[ ! -e "$BN_BIN_DIR/workspan" ] && [ ! -e "$BN_BIN_DIR/workspan-mcp" ]
apply --from-build --components binaries
second="$receipt"
apply --from-build --components binaries
third="$receipt"
set +e
bash "$repo/install.sh" --undo "$second" > /dev/null 2>&1
status=$?
set -e
[ "$status" = 2 ] && [ -x "$BN_BIN_DIR/workspan" ]
bash "$repo/install.sh" --undo "$third"
bash "$repo/install.sh" --undo "$second"
bash "$repo/install.sh" --undo "$second"
[ ! -e "$BN_BIN_DIR/workspan" ]

rm "$HOME/.tmux.conf"
mkdir "$HOME/user-directory"
ln -s "$HOME/user-directory" "$HOME/.tmux.conf"
apply --components tmux-config --force-home
link_receipt="$receipt"
[ -z "$(find "$HOME/user-directory" -mindepth 1 -print)" ]
bash "$repo/install.sh" --undo "$link_receipt"
[ "$(readlink "$HOME/.tmux.conf")" = "$HOME/user-directory" ]
(
  source "$repo/scripts/install-transaction.sh"
  source "$repo/scripts/install-stow.sh"
  mkdir -p "$tmp/stow/pkg/.tool" "$HOME/.tool"
  printf shipped > "$tmp/stow/pkg/.tool/config"
  printf mine > "$HOME/.tool/config"
  ws_install_components=dotfiles; force_home=1
  workspan_install_begin > "$tmp/stow-receipt"
  bn_install_stow "$tmp/stow" "$HOME" 1 >/dev/null
  workspan_install_finish
)
stow_receipt=$(sed -n 's/^Installation receipt: //p' "$tmp/stow-receipt")
bash "$repo/install.sh" --undo "$stow_receipt"
[ "$(cat "$HOME/.tool/config")" = mine ]

apply --from-build --components binaries,scheduler
external_receipt="$receipt"
external_dir="$XDG_STATE_HOME/workspan/installations/$external_receipt"
[ "$(cat "$external_dir/status")" = complete ]
[ "$(cat "$external_dir/retained")" = scheduler ]
grep -q 'Retained external effects' "$tmp/out"
grep -qx scheduler "$tmp/out"
set +e
bash "$repo/install.sh" --undo "$external_receipt" --preview > "$tmp/external-preview" 2>&1
preview_status=$?
bash "$repo/install.sh" --undo "$external_receipt" > "$tmp/external-undo" 2>&1
undo_status=$?
set -e
[ "$preview_status" = 2 ] && [ "$undo_status" = 2 ]
grep -q 'partial=1' "$tmp/external-preview"
grep -q 'Retained external effects' "$tmp/external-undo"
grep -qx scheduler "$tmp/external-undo"
[ ! -e "$BN_BIN_DIR/workspan" ] && [ ! -e "$BN_BIN_DIR/workspan-mcp" ]

# Exercise a persisted prepared operation without requiring a successful exit trap.
(
  source "$repo/scripts/install-transaction.sh"
  atomic_install() { cp "$1" "$2"; chmod 755 "$2"; }
  ws_install_components=binaries
  workspan_install_begin > "$tmp/interrupted"
  workspan_install_publish binary "$tmp/build/local/workspan" "$BN_BIN_DIR/workspan"
  printf prepared > "$ws_install_run/operations/00000001/status"
  trap - EXIT
  rm "$ws_install_store/lock/pid"
  rmdir "$ws_install_store/lock"
)
interrupted=$(sed -n 's/^Installation receipt: //p' "$tmp/interrupted")
bash "$repo/install.sh" --undo "$interrupted"
[ ! -e "$BN_BIN_DIR/workspan" ]

printf 'original executable\n' > "$BN_BIN_DIR/workspan"
chmod 700 "$BN_BIN_DIR/workspan"
interrupted_replacement() (
  local phase="$1"
  source "$repo/scripts/install-transaction.sh"
  atomic_install() {
    if [ "$phase" = before ]; then return 1; fi
    cp "$1" "$2" && chmod 755 "$2"
    return 1
  }
  ws_install_components=binaries; force_home=1
  workspan_install_begin > "$tmp/replacement"
  if workspan_install_publish binary "$tmp/build/local/workspan" "$BN_BIN_DIR/workspan"; then
    echo "expected injected failure" >&2; exit 1
  fi
)
for phase in before after; do
  interrupted_replacement "$phase"
  interrupted=$(sed -n 's/^Installation receipt: //p' "$tmp/replacement")
  bash "$repo/install.sh" --undo "$interrupted"
  [ "$(cat "$BN_BIN_DIR/workspan")" = 'original executable' ]
  [ "$(stat -c %a "$BN_BIN_DIR/workspan")" = 700 ]
done

(
  source "$repo/scripts/install-transaction.sh"
  atomic_install() { cp "$1" "$2"; chmod 755 "$2"; }
  ws_install_components=binaries
  workspan_install_begin > "$tmp/ownership-baseline"
  workspan_install_publish binary "$tmp/build/local/workspan" "$HOME/ownership-existing"
  workspan_install_finish
)
owner_key=$(printf '%s' "$HOME/ownership-existing" | sha256sum | cut -d ' ' -f1)
baseline_owner=$(cat "$XDG_STATE_HOME/workspan/installations/owners/$owner_key")
ownership_interruption() (
  local boundary="$1" target operation
  source "$repo/scripts/install-transaction.sh"
  atomic_install() { cp "$1" "$2"; chmod 755 "$2"; }
  workspan_install_state() {
    if [ "$boundary:$2" = undone:undone ]; then return 1; fi
    printf '%s' "$2" > "$1"
    [ "$boundary:$2" != prepared:prepared ]
  }
  ws_install_components=binaries
  workspan_install_begin > "$tmp/ownership-receipt"
  for target in "$HOME/ownership-existing" "$HOME/ownership-absent"; do
    if [ "$boundary" = prepared ]; then
      if workspan_install_publish binary "$tmp/build/local/workspan-mcp" "$target"; then
        echo "expected interruption before ownership claim" >&2; exit 1
      fi
    else workspan_install_publish binary "$tmp/build/local/workspan-mcp" "$target"
    fi
  done
  if [ "$boundary" = undone ]; then
    for operation in "$ws_install_run/operations/"*; do
      if workspan_install_undo_operation "$operation"; then
        echo "expected interruption before recording undone" >&2; exit 1
      fi
    done
  fi
)
for boundary in prepared undone; do
  ownership_interruption "$boundary"
  interrupted=$(sed -n 's/^Installation receipt: //p' "$tmp/ownership-receipt")
  if [ "$boundary" = prepared ]; then
    printf 'run.unrelated/00000001' > "$XDG_STATE_HOME/workspan/installations/owners/$owner_key"
    set +e
    bash "$repo/install.sh" --undo "$interrupted" > "$tmp/ownership-conflict" 2>&1
    status=$?
    set -e
    [ "$status" = 2 ]
    [ "$(cat "$XDG_STATE_HOME/workspan/installations/owners/$owner_key")" = run.unrelated/00000001 ]
    cmp "$tmp/build/local/workspan" "$HOME/ownership-existing"
    printf '%s' "$baseline_owner" > "$XDG_STATE_HOME/workspan/installations/owners/$owner_key"
  fi
  bash "$repo/install.sh" --undo "$interrupted"
  bash "$repo/install.sh" --undo "$interrupted"
  cmp "$tmp/build/local/workspan" "$HOME/ownership-existing"
  [ ! -e "$HOME/ownership-absent" ]
  [ "$baseline_owner" = "$(cat "$XDG_STATE_HOME/workspan/installations/owners/$owner_key")" ]
done

interrupted_replacement after
interrupted=$(sed -n 's/^Installation receipt: //p' "$tmp/replacement")
operation="$XDG_STATE_HOME/workspan/installations/$interrupted/operations/00000001"
printf 'corrupt backup\n' > "$operation/backup"
set +e
bash "$repo/install.sh" --undo "$interrupted" > /dev/null 2>&1
status=$?
set -e
[ "$status" = 2 ]
cmp "$tmp/build/local/workspan" "$BN_BIN_DIR/workspan"
printf '/outside-the-approved-roots\n' > "$operation/target"
set +e
bash "$repo/install.sh" --undo "$interrupted" > /dev/null 2>&1
status=$?
set -e
[ "$status" = 2 ]
printf 999 > "$XDG_STATE_HOME/workspan/installations/$interrupted/version"
if bash "$repo/install.sh" --undo "$interrupted" > /dev/null 2>&1; then
  echo "unknown receipt version accepted" >&2; exit 1
fi
if bash "$repo/install.sh" --undo '../../escape' > /dev/null 2>&1; then exit 1; fi

mkdir "$HOME/shadow-real"
printf '#!/bin/sh\necho old-shadow\n' > "$HOME/shadow-real/workspan"
chmod 755 "$HOME/shadow-real/workspan"
ln -s "$HOME/shadow-real" "$HOME/.bin"
PATH="$HOME/.bin:$PATH" BN_BIN_DIR="$HOME/switched-bin" \
  apply --from-build --components binaries,links --force-home
[ "$(readlink "$HOME/shadow-real/workspan")" = "$HOME/switched-bin/workspan" ]
bash "$repo/install.sh" --undo "$receipt"
[ "$("$HOME/shadow-real/workspan")" = old-shadow ]
[ "$(readlink "$HOME/.bin")" = "$HOME/shadow-real" ]
echo "check-install-undo: ok"
