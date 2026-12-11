#!/bin/sh
# stow-check-legacy.sh — the shell version, kept only as stow-check.sh's fallback for a workspan binary
# that predates `workspan wt stow-check`. Delete once every machine runs a release that has it.
#
# stow skill: one line per check, `ok`, `info` or `block`, and exit 1 when anything blocks.
#
#   block  uncommitted files, commits on no remote, session capture not working
#   info   the active plan's next open step, the governing task
#
# Read-only. Judging whether the work meets its criteria, and recording what remains, stays with
# the agent.
set -u

blocked=0
say() { printf '%-5s  %s\n' "$1" "$2"; [ "$1" = block ] && blocked=1; return 0; }

if ! git rev-parse --git-dir >/dev/null 2>&1; then
  say block "not in a git worktree"
  exit 1
fi

dirty=$(git status --porcelain | wc -l | tr -d ' ')
if [ "$dirty" -gt 0 ]; then say block "$dirty uncommitted file(s) — commit or record them"
else say ok "worktree clean"; fi

unpushed=$(git log --oneline HEAD --not --remotes 2>/dev/null | wc -l | tr -d ' ')
if [ "$unpushed" -gt 0 ]; then say block "$unpushed commit(s) on no remote — push them"
else say ok "every commit is on a remote"; fi

if next=$(workspan plan next 2>/dev/null); then
  case "$next" in
    done*) say ok "plan: $next" ;;
    *) say info "plan: step $next still open — record it on the task if it stays undone" ;;
  esac
else
  say info "no active plan"
fi

task=$(workspan discover 2>/dev/null | head -n 1)
[ -n "$task" ] && say info "task: $task"

if command -v entire >/dev/null 2>&1; then
  cap=$(entire status 2>&1); rc=$?
  first=$(printf '%s\n' "$cap" | grep -v '^[[:space:]]*$' | head -n 1)
  if [ "$rc" -ne 0 ] || printf '%s' "$first" | grep -Eqi 'not set up|disabled|error|fail'; then
    say block "capture: $first — this session may not be saved"
  else
    say ok "capture: $first"
  fi
else
  say block "capture: entire is not installed — this session is not saved"
fi

exit "$blocked"
