#!/bin/sh
# tmux-bang.sh — run a command the user has to interact with (sudo, a login, a confirmation)
# in a pane beside the agent, as if they had typed `! <command>` themselves.
#
# Usage: tmux-bang.sh [--window NAME] [--cwd DIR] [--no-confirm] [--wait] '<command>'
#
# The pane shows the command (control characters made visible) and runs it only after the user
# answers y; a refusal exits 125. A `sudo` shim adds -A with SUDO_ASKPASS=bn-askpass, so a plain
# `sudo …` gets its password from 1Password (one approval per pane). Output is logged with
# script(1) so the pane stays a real terminal. On success the pane closes; on failure it waits
# for Enter so the user can read the error. The exit code is signalled on a tmux channel.
#
# --no-confirm is the agent's own long job (a build, a test suite): no prompt, and the pane closes
# whatever the exit code — read the log and exit file instead of the pane. --cwd sets where it runs.
#
# Without --wait it prints the pane, log, exit file and channel and returns at once.
# With --wait it blocks until the command finishes, prints the log tail and exits with its
# code: run it in the background and wait once on its completion.
set -eu

window=
wait=
confirm=1
cwd=$PWD
while [ $# -gt 0 ]; do
  case $1 in
    --window) window=${2:?--window needs a name}; shift 2 ;;
    --wait) wait=1; shift ;;
    --no-confirm) confirm=; shift ;;
    --cwd) cwd=${2:?--cwd needs a directory}; shift 2 ;;
    --) shift; break ;;
    -*) echo "tmux-bang.sh: unknown option $1" >&2; exit 64 ;;
    *) break ;;
  esac
done
[ $# -eq 1 ] || { echo "usage: tmux-bang.sh [--window NAME] [--cwd DIR] [--no-confirm] [--wait] '<command>'" >&2; exit 64; }
cmd=$1

if [ -z "${TMUX:-}" ] || [ -z "${TMUX_PANE:-}" ] || ! command -v tmux >/dev/null 2>&1; then
  printf 'No tmux here. Run it yourself: ! %s\n' "$cmd" >&2
  exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
id="$(date +%s)-$$"
dir="${XDG_RUNTIME_DIR:-/tmp}/bn-bang/$id"
mkdir -p "$dir/bin"
chmod 700 "${XDG_RUNTIME_DIR:-/tmp}/bn-bang" "$dir"
chan="bn-bang-$id"

printf '%s\n' "$cmd" > "$dir/cmd"
real_sudo=$(command -v sudo || echo /usr/bin/sudo)
cat > "$dir/bin/sudo" <<SHIM
#!/bin/sh
exec env SUDO_ASKPASS='$here/bn-askpass' "$real_sudo" -A "\$@"
SHIM
chmod +x "$dir/bin/sudo"

cat > "$dir/run" <<RUN
#!/bin/sh
export PATH='$dir/bin':"\$PATH"
# Read once: the text shown is the text run, whatever happens to the file afterwards.
BN_BANG_CMD=\$(cat '$dir/cmd'); export BN_BANG_CMD
lines=\$(printf '%s\n' "\$BN_BANG_CMD" | wc -l)
confirm='$confirm'
if [ -n "\$confirm" ]; then
  printf '\033[1m── agent asks you to run (%s line(s)) ──\033[0m\n' "\$lines"
  printf '%s\n' "\$BN_BANG_CMD" | cat -v
  printf '\nRun it? [y/N] '
  read -r answer
  case "\$answer" in
    y|Y|yes) ;;
    *) echo 125 > '$dir/exit'; tmux wait-for -S '$chan'; echo declined; exit 125 ;;
  esac
else
  printf '\033[1m── agent job ──\033[0m\n'
  printf '%s\n' "\$BN_BANG_CMD" | cat -v
fi
if script --version >/dev/null 2>&1; then
  script -qefc 'sh -c "\$BN_BANG_CMD"' '$dir/log'
else
  sh -c "\$BN_BANG_CMD"
fi
code=\$?
printf '%s\n' "\$code" > '$dir/exit'
tmux wait-for -S '$chan'
if [ "\$code" -ne 0 ] && [ -n "\$confirm" ]; then
  printf '\n── exited %s — press Enter to close ──' "\$code"
  read -r _
fi
exit "\$code"
RUN
chmod +x "$dir/run"

open() {
  if [ -n "$window" ]; then
    tmux new-window -d -t "$(tmux display-message -p -t "$TMUX_PANE" '#{session_name}'):" \
      -n "$window" -c "$cwd" -P -F '#{pane_id}' "sh '$dir/run'"
  else
    tmux split-window -d -h -t "$TMUX_PANE" -c "$cwd" -P -F '#{pane_id}' "sh '$dir/run'"
  fi
}
pane=$(open 2>/dev/null || true)
[ -n "$pane" ] || pane=$(open)
[ -n "$pane" ] || { echo "tmux-bang.sh: tmux refused the pane" >&2; exit 1; }

printf 'pane=%s\nlog=%s/log\nexit=%s/exit\nchannel=%s\n' "$pane" "$dir" "$dir" "$chan"
[ -n "$wait" ] || exit 0

tmux wait-for "$chan"
code=$(cat "$dir/exit" 2>/dev/null || echo 1)
if [ -f "$dir/log" ]; then
  echo "--- last lines of log ---"
  tail -n 40 "$dir/log"
fi
echo "--- exited $code ---"
exit "$code"
