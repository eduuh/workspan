#!/bin/sh
# orient.sh [focus] — everything start-session reads, in one pass: the governing task and matching
# workflows, git state, how far behind the base this branch is, the task's context document, the
# repo's open tasks, and the active plan's next step. Read-only.
#
# What to make of it — the goal, the blockers, the first action — stays with the agent.
set -u

section() { printf '\n== %s ==\n' "$1"; }

section discover
d=$(workspan discover ${1:+"$1"} 2>&1)
printf '%s\n' "$d"

section git
git status --short --branch 2>&1 | head -n 30
workspan wt base-check 2>&1

id=$(printf '%s\n' "$d" | sed -n 's/.*workspan task doc \(t[0-9][0-9]*\).*/\1/p' | head -n 1)
section "task context${id:+ ($id)}"
if [ -n "$id" ] && doc=$(workspan task doc "$id" 2>/dev/null) && [ -f "$doc" ]; then
  echo "$doc"
  head -n 80 "$doc"
else
  echo "no governing task — do not create one just to orient"
fi

section "open tasks in this repo"
workspan task --repo . 2>&1 | head -n 15

section plan
workspan plan next 2>/dev/null || echo "no active plan"
