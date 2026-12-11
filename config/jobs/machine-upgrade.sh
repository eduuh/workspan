#!/bin/sh
# machine-upgrade -- bring workspan on tunnel hosts up to this machine's origin/main, and check it.
#
#   sh machine-upgrade.sh [--go] [machine...]   default: every tunnel host; dry run without --go
#
# Per machine: fast-forward its main worktree (it pulls; a machine without GitHub credentials is
# pushed origin/main over ssh instead, so it never hangs on a login prompt), then `./build.sh` and
# `workspan run tunnel-setup` as a remote-job.sh job, so a dropped tunnel does not kill the build.
# All machines build at once; one wait, then each machine's workspan hash against origin/main.
set -u

GO=
[ "${1:-}" = --go ] && { GO=1; shift; }
here=$(cd "$(dirname "$0")" && pwd)
# origin/main is this repo's: from cron or another checkout, git would read and push the wrong one.
cd "$here/../.." || exit 1
hosts=${*:-$(awk '/^# >>> bn tunnel /{print $5}' "$HOME/.ssh/config" 2>/dev/null)}
[ -n "$hosts" ] || { echo "machine-upgrade: no tunnel hosts (see workspan machine tunnels)" >&2; exit 2; }

git fetch -q origin main || { echo "machine-upgrade: git fetch failed here" >&2; exit 1; }
want=$(git rev-parse --short=7 origin/main)
remote() { ssh -o BatchMode=yes -o ConnectTimeout=15 "$1" "$2"; }
# The machine's main worktree: workspan's, or the pre-rename bn one.
FIND='for d in ~/projects/worktree/workspan/main ~/projects/worktree/bn/main; do [ -d "$d" ] && { echo "$d"; break; }; done'

for h in $hosts; do
  dir=$(remote "$h" "$FIND" 2>/dev/null)
  if [ -z "$dir" ]; then echo "$h: unreachable or no main worktree — skipped"; continue; fi
  if [ -z "$GO" ]; then
    echo "$h: would fast-forward $dir to $want, then ./build.sh && workspan run tunnel-setup"
    continue
  fi
  if ! remote "$h" "cd $dir && GIT_TERMINAL_PROMPT=0 git pull -q --ff-only" 2>/dev/null; then
    bare=$(remote "$h" "cd $dir && cd \"\$(git rev-parse --git-common-dir)\" && pwd")
    git push -q "ssh://$h$bare" origin/main:refs/remotes/origin/main &&
      remote "$h" "cd $dir && git merge -q --ff-only origin/main" ||
      { echo "$h: could not fast-forward $dir — skipped"; continue; }
  fi
  sh "$here/remote-job.sh" "$h" start upgrade "cd $dir && ./build.sh && workspan run tunnel-setup" &&
    echo "$h: building"
done
[ -n "$GO" ] || { echo "dry run — rerun with --go to upgrade"; exit 0; }

rc=0
for h in $hosts; do
  [ "$(sh "$here/remote-job.sh" "$h" status upgrade 2>/dev/null)" = unknown ] && continue
  sh "$here/remote-job.sh" "$h" follow upgrade >/dev/null 2>&1 || { echo "$h: build failed (remote-job.sh $h follow upgrade)"; rc=1; continue; }
  got=$(remote "$h" 'PATH=$HOME/.local/bin:$HOME/.bn/bin:$PATH workspan --version' 2>/dev/null |
    sed -n 's/.*git \([0-9a-f]\{7\}\).*/\1/p')
  if [ "$got" = "$want" ]; then echo "$h: ok ($got)"; else echo "$h: workspan is ${got:-?}, want $want"; rc=1; fi
done
exit "$rc"
