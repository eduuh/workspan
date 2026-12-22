#!/bin/bash
# Lends this Mac to GitHub Actions while it is plugged in: one disposable Linux VM per job.
#
#   ci-mac-runner.sh image     build (or rebuild) the ci-base Lima guest every job clones
#   ci-mac-runner.sh tick      if on AC power with disk to spare and a job this Mac can take is
#                              queued, clone ci-base, run one ephemeral runner, delete the clone
#   ci-mac-runner.sh install   run `tick` every minute from a launchd agent
#   ci-mac-runner.sh uninstall remove the launchd agent
#
# The VM is the isolation boundary: no host mounts, no port forwards, no host Docker, no secrets.
# Only a short-lived runner registration token enters it, over stdin. A PR job therefore reaches
# nothing of the host's but the network.
#
# Per-machine settings: ~/.config/bn/ci-mac-runner.env (sourced if present).
set -euo pipefail

# shellcheck source=/dev/null
[ -f "$HOME/.config/bn/ci-mac-runner.env" ] && . "$HOME/.config/bn/ci-mac-runner.env"
# owner/repo=extra,labels; the runner also gets self-hosted, Linux, ARM64 and mac-vm.
REPOS=${CI_MAC_REPOS:-"eduuh/wira360=ci eduuh/workspan=bn-ci,disposable-ci"}
CPUS=${CI_MAC_CPUS:-6}
MEMORY_GB=${CI_MAC_MEMORY_GB:-8}
DISK_GB=${CI_MAC_DISK_GB:-50}
MIN_FREE_GB=${CI_MAC_MIN_FREE_GB:-30}
IDLE_MIN=${CI_MAC_IDLE_MIN:-10}
MAX_MIN=${CI_MAC_MAX_MIN:-90}
BASE=ci-base
LABEL=com.workspan.ci-mac-runner
here=$(cd "$(dirname "$0")" && pwd)

log() { printf '%s %s\n' "$(date '+%F %T')" "$*"; }

image() {
  limactl delete -f "$BASE" >/dev/null 2>&1 || true
  limactl create --name="$BASE" --tty=false --plain --vm-type=vz \
    --cpus="$CPUS" --memory="$MEMORY_GB" --disk="$DISK_GB" template:ubuntu-24.04
  limactl start --tty=false "$BASE"
  local version tmux_version
  version=$(gh api repos/actions/runner/releases/latest -q .tag_name | sed 's/^v//')
  tmux_version=$(grep -m1 '^BN_TMUX_VERSION=' "$here/../../../scripts/install-tmux.sh" | sed 's/.*:-\([^}]*\)}.*/\1/')
  limactl shell "$BASE" sudo sh -s -- "$version" "${tmux_version:?no BN_TMUX_VERSION in scripts/install-tmux.sh}" \
    <"$here/../ci-guest/provision.sh"
  limactl stop "$BASE"
  log "$BASE built"
}

available() {
  pmset -g batt | head -1 | grep -q "AC Power" || { log "on battery"; return 1; }
  local free
  free=$(df -Pk "$HOME" | awk 'NR == 2 { print int($4 / 1048576) }')
  [ "$free" -ge "$MIN_FREE_GB" ] || { log "only ${free} GB free, need $MIN_FREE_GB"; return 1; }
  limactl list --format '{{.Name}} {{.Status}}' | grep -qx "$BASE Stopped" ||
    { log "$BASE missing or running; run: $0 image"; return 1; }
}

# True when a queued job in $1 asks only for labels in the JSON array $2.
wanted() {
  local repo=$1 ours=$2 id
  for status in queued in_progress; do
    for id in $(gh api "repos/$repo/actions/runs?status=$status&per_page=20" -q '.workflow_runs[].id'); do
      gh api "repos/$repo/actions/runs/$id/jobs" | jq -e --argjson ours "$ours" '
        ($ours | map(ascii_downcase)) as $o
        | any(.jobs[]; .status == "queued" and (.labels | length > 0)
              and all(.labels[]; ascii_downcase as $l | $o | index($l)))' >/dev/null && return 0
    done
  done
  return 1
}

runner_field() { # repo name jq-field
  gh api "repos/$1/actions/runners?per_page=100" -q ".runners[] | select(.name == \"$2\") | .$3"
}

deregister() {
  local id
  id=$(runner_field "$1" "$2" id || true)
  [ -z "$id" ] || gh api -X DELETE "repos/$1/actions/runners/$id" >/dev/null || true
}

# Anything named ci-job-* at the start of a tick is left over from a crash: launchd never
# overlaps two ticks, so no live job can own it.
sweep() {
  local vm
  for vm in $(limactl list --format '{{.Name}}' | grep '^ci-job-' || true); do
    log "removing stale $vm"
    limactl delete -f "$vm" >/dev/null 2>&1 || true
  done
}

run_job() {
  local repo=$1 labels=$2 busy=0 name pid started now
  name="ci-job-$(date +%s)"
  log "$repo: starting $name ($labels)"
  limactl clone --tty=false "$BASE" "$name" --cpus="$CPUS" --memory="$MEMORY_GB" >/dev/null
  limactl start --tty=false "$name" >/dev/null 2>&1
  # shellcheck disable=SC2016 # the bash -c program expands in the guest
  gh api -X POST "repos/$repo/actions/runners/registration-token" -q .token |
    limactl shell --workdir / "$name" sudo -u runner -H bash -c '
      set -e
      cd /opt/actions-runner
      IFS= read -r ACTIONS_RUNNER_INPUT_TOKEN
      export ACTIONS_RUNNER_INPUT_TOKEN
      ./config.sh --unattended --ephemeral --url "https://github.com/$1" --name "$2" --labels "$3"
      unset ACTIONS_RUNNER_INPUT_TOKEN
      exec ./run.sh' _ "$repo" "$name" "$labels" &
  pid=$!
  # Expanded now: the trap runs after these locals are gone. A failure before this line leaves
  # the clone for the next tick's sweep.
  # shellcheck disable=SC2064
  trap "kill $pid 2>/dev/null; limactl delete -f $name >/dev/null 2>&1; deregister $repo $name; rm -rf \"$HOME/.local/state/workspan/ci-mac-runner.lock\"" EXIT
  started=$(date +%s)
  while kill -0 "$pid" 2>/dev/null; do
    sleep 30
    now=$(date +%s)
    if [ "$busy" = 0 ] && [ "$(runner_field "$repo" "$name" busy || true)" = true ]; then
      busy=1
      log "$name: took a job"
    fi
    if [ "$busy" = 0 ] && [ $((now - started)) -gt $((IDLE_MIN * 60)) ]; then
      log "$name: no job after $IDLE_MIN min (another runner took it); stopping"
      break
    fi
    if [ $((now - started)) -gt $((MAX_MIN * 60)) ]; then
      log "$name: over $MAX_MIN min; stopping"
      break
    fi
  done
  log "$name: done"
}

# One tick at a time, whether launchd or a person started it: sweep() deletes every ci-job-* VM,
# so a second tick would kill the first one's job. mkdir is atomic; a lock whose pid is gone is
# stale and taken over.
lock() {
  local dir="$HOME/.local/state/workspan/ci-mac-runner.lock"
  mkdir -p "$(dirname "$dir")"
  if ! mkdir "$dir" 2>/dev/null; then
    kill -0 "$(cat "$dir/pid" 2>/dev/null)" 2>/dev/null && return 1
    rm -rf "$dir"
    mkdir "$dir" 2>/dev/null || return 1
  fi
  echo $$ >"$dir/pid"
  # shellcheck disable=SC2064 # expanded now: $dir is local and gone when the trap runs
  trap "rm -rf '$dir'" EXIT
}

tick() {
  lock || return 0
  sweep
  available || return 0
  local entry repo extra ours
  for entry in $REPOS; do
    repo=${entry%%=*}
    extra=${entry#*=}
    ours=$(printf '%s' "self-hosted,Linux,ARM64,mac-vm,$extra" | jq -Rc 'split(",")')
    if wanted "$repo" "$ours"; then
      run_job "$repo" "mac-vm,$extra"
      return 0
    fi
  done
}

plist="$HOME/Library/LaunchAgents/$LABEL.plist"
install_agent() {
  local state="$HOME/.local/state/workspan"
  mkdir -p "$state" "$(dirname "$plist")"
  cat >"$plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key><array><string>$here/ci-mac-runner.sh</string><string>tick</string></array>
  <key>StartInterval</key><integer>60</integer>
  <key>EnvironmentVariables</key><dict>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
  <key>StandardOutPath</key><string>$state/ci-mac-runner.log</string>
  <key>StandardErrorPath</key><string>$state/ci-mac-runner.log</string>
</dict></plist>
EOF
  launchctl bootout "gui/$(id -u)/$LABEL" 2>/dev/null || true
  launchctl bootstrap "gui/$(id -u)" "$plist"
  log "installed $plist; log: $state/ci-mac-runner.log"
}

case "${1:-}" in
  image) image ;;
  tick) tick ;;
  install) install_agent ;;
  uninstall)
    launchctl bootout "gui/$(id -u)/$LABEL" 2>/dev/null || true
    rm -f "$plist"
    ;;
  *) sed -n '2,10p' "$0" >&2; exit 2 ;;
esac
