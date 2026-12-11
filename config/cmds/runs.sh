#!/bin/sh
# description: Inspect retained command runs, task timelines, logs and exact-command reruns
# usage: runs [--json | --status | --logs id | --rerun id | --pick] [--timeline TASK_UID [--source NODE=RUNS_ROOT]]
set -eu
exec python3 "$(dirname "$0")/runs.py" "$@"
