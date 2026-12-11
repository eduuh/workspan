#!/usr/bin/env python3
"""Durable foreground command results and their terminal/tmux views."""
import argparse
import fcntl
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid


RUN_ID = re.compile(r"[0-9]{20}-[0-9a-f]{32}")
STATES = {"running", "passed", "failed", "cancelled", "timed_out"}
DISPLAY_STATES = {
    "running": "RUN", "passed": "PASS", "failed": "FAIL",
    "cancelled": "CANCEL", "timed_out": "TIMEOUT", "unknown": "UNKNOWN",
}
CORRELATION_ENV = {
    key: f"BN_CMD_{key.upper()}"
    for key in ("task_uid", "attempt_id", "session_id", "node_id", "verification_run_id")
}


def valid_identifier(value):
    return isinstance(value, str) and 0 < len(value) <= 256 and value.isprintable()


def finite_number(value):
    return (type(value) in (int, float)
            and -sys.float_info.max <= value <= sys.float_info.max and math.isfinite(value))


def workspace_path(cwd):
    cwd = Path(cwd).resolve()
    result = subprocess.run(
        ["git", "-C", str(cwd), "rev-parse", "--show-toplevel"],
        capture_output=True, text=True, timeout=5,
    )
    return Path(result.stdout.rstrip("\n")).resolve() if result.returncode == 0 else cwd


def records_root():
    cache = os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
    return Path(cache) / "bn/commands/runs"


def records_directory(workspace):
    key = hashlib.sha256(str(workspace).encode()).hexdigest()
    return records_root() / key


class RunRecord:
    def __init__(self, args, log_path):
        cwd = Path.cwd().resolve()
        workspace = workspace_path(cwd)
        directory = records_directory(workspace)
        directory.mkdir(parents=True, exist_ok=True, mode=0o700)
        directory.chmod(0o700)
        directory.parent.chmod(0o700)
        identifier = f"{time.time_ns():020d}-{uuid.uuid4().hex}"
        self.path = directory / f"{identifier}.json"
        fd = os.open(self.path.with_suffix(".lock"), os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600)
        self.lock = os.fdopen(fd, "r+b")
        self.data = {
            "id": identifier, "workspace": str(workspace), "cwd": str(cwd),
            "command": args.command, "label": args.label or Path(args.command[0]).name,
            "interval": args.interval, "idle_after": args.idle_after,
            "started_at": time.time(), "finished_at": None, "duration": 0,
            "state": "running", "exit_code": None, "log": str(log_path),
        }
        if getattr(args, "timeout", None) is not None:
            self.data["timeout_seconds"] = args.timeout
        for key, variable in CORRELATION_ENV.items():
            value = os.environ.get(variable)
            if value:
                if valid_identifier(value):
                    self.data[key] = value
                else:
                    print(f"run: ignoring invalid correlation field: {key}", file=sys.stderr)
        try:
            fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.write()
        except OSError:
            self.close()
            raise

    def write(self):
        fd, name = tempfile.mkstemp(prefix=".record-", dir=self.path.parent)
        temporary = Path(name)
        try:
            with os.fdopen(fd, "w") as file:
                json.dump(self.data, file)
                file.write("\n")
            temporary.replace(self.path)
        finally:
            temporary.unlink(missing_ok=True)

    def update(self, duration, code=None, cancelled=False, *, timed_out=False,
               timeout_seconds=None, signal=None, cleanup_complete=None):
        data = dict(self.data, duration=duration)
        metadata = {
            "timeout_seconds": timeout_seconds, "signal": signal,
            "cleanup_complete": cleanup_complete,
        }
        data.update({key: value for key, value in metadata.items() if value is not None})
        if code is not None:
            state = "passed" if code == 0 and data.get("cleanup_complete") is not False else "failed"
            if cancelled:
                state = "cancelled"
            if timed_out:
                state = "timed_out"
            data.update(
                exit_code=code, finished_at=time.time(), state=state,
            )
        elif timed_out:
            raise ValueError("timed_out requires a terminal exit code")
        validate_record(data, self.path, Path(data["workspace"]))
        self.data = data
        self.write()

    def close(self):
        self.lock.close()


def validate_record(record, path, workspace):
    if not isinstance(record, dict):
        raise ValueError(f"invalid run record: {path}")
    strings = ("id", "workspace", "cwd", "label", "log")
    numbers = ("started_at", "duration", "interval", "idle_after")
    command = record.get("command")
    valid = (
        all(isinstance(record.get(key), str) and "\0" not in record[key] for key in strings)
        and all(finite_number(record.get(key)) for key in numbers)
        and record["id"] == path.stem and RUN_ID.fullmatch(record["id"])
        and record["workspace"] == str(workspace)
        and Path(record["cwd"]).is_absolute() and Path(record["log"]).is_absolute()
        and isinstance(record.get("state"), str) and record["state"] in STATES
        and isinstance(command, list) and command
        and all(isinstance(arg, str) and "\0" not in arg for arg in command)
        and record["duration"] >= 0 and record["interval"] > 0 and record["idle_after"] > 0
        and all(record.get(key) is None or valid_identifier(record[key])
                for key in CORRELATION_ENV)
    )
    if valid:
        timeout = record.get("timeout_seconds")
        signal = record.get("signal")
        cleanup = record.get("cleanup_complete")
        valid = (
            (timeout is None or (finite_number(timeout) and timeout > 0))
            and (signal is None or (type(signal) is int and signal > 0))
            and (cleanup is None or type(cleanup) is bool)
            and not (record["state"] == "passed" and cleanup is False)
        )
    if valid:
        if record["state"] == "running":
            valid = record.get("exit_code") is None and record.get("finished_at") is None
        else:
            valid = (
                type(record.get("exit_code")) is int
                and record["exit_code"] >= 0
                and finite_number(record.get("finished_at"))
                and (record["state"] in {"cancelled", "timed_out"}
                     or (record["state"] == "failed" and record.get("cleanup_complete") is False)
                     or (record["exit_code"] == 0) == (record["state"] == "passed"))
            )
    if not valid:
        raise ValueError(f"invalid run record: {path}")


def runner_is_alive(path):
    try:
        with path.with_suffix(".lock").open("r+b") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
        return False
    except FileNotFoundError:
        return False


def read_records(cwd):
    workspace = workspace_path(cwd)
    records = []
    for path in sorted(records_directory(workspace).glob("*.json"), reverse=True):
        try:
            record = json.loads(path.read_text())
        except json.JSONDecodeError as error:
            raise ValueError(f"invalid run record: {path}: {error}") from error
        validate_record(record, path, workspace)
        if record["state"] == "running":
            if runner_is_alive(path):
                record["duration"] = max(0, time.time() - record["started_at"])
            else:
                # Re-read after taking the lock: the writer may have just committed its result.
                record = json.loads(path.read_text())
                validate_record(record, path, workspace)
                if record["state"] == "running":
                    record["state"] = "unknown"
        records.append(record)
    return records


def source_paths(root, warnings):
    for directory in sorted(root.iterdir()):
        if directory.is_symlink():
            warnings.append(f"symlink in record source: {directory}")
            continue
        if not directory.is_dir() or not re.fullmatch(r"[0-9a-f]{64}", directory.name):
            continue
        try:
            for path in sorted(directory.iterdir()):
                if path.suffix == ".json":
                    yield path
        except OSError as error:
            warnings.append(str(error))


def timeline_row(record, source, local):
    row = {key: record[key] for key in (
        "workspace", "started_at", "finished_at", "duration", "state", "exit_code",
        *CORRELATION_ENV, "timeout_seconds", "signal", "cleanup_complete",
    ) if key in record}
    row.update(
        command_run_id=record["id"], source=source,
        liveness="unknown" if record["state"] == "running" else "not_applicable",
    )
    availability = "unknown"
    if local:
        availability = "available" if Path(record["log"]).is_file() else "missing"
    row["log"] = {
        "node_id": record.get("node_id"), "path": record["log"],
        "availability": availability,
    }
    return row


def read_timeline(task_uid, extra_sources):
    if not valid_identifier(task_uid):
        raise ValueError("invalid task UID")
    sources = [("local", records_root(), True)]
    for value in extra_sources:
        name, separator, root = value.partition("=")
        if not separator or not root or not valid_identifier(name) or name == "local":
            raise ValueError("source must be NODE=RUNS_ROOT with a non-local node name")
        if any(source[0] == name for source in sources):
            raise ValueError(f"duplicate source name: {name}")
        sources.append((name, Path(root).expanduser().absolute(), False))
    result = {
        "task_uid": task_uid, "coverage": "listed_sources_only",
        "ordering": "recorded_wall_clock", "sources": [], "incomplete": False,
        "warnings": [], "runs": [],
    }
    seen = {}
    for name, root, local in sources:
        status = {"name": name, "root": str(root), "status": "available"}
        result["sources"].append(status)
        try:
            if local and not root.exists():
                status["status"] = "no_retained_data"
                continue
            for path in source_paths(root, result["warnings"]):
                try:
                    if path.is_symlink() or not path.is_file():
                        raise ValueError(f"not a regular record file: {path}")
                    record = json.loads(path.read_text())
                    workspace = record.get("workspace") if isinstance(record, dict) else None
                    if not isinstance(workspace, str) or not Path(workspace).is_absolute():
                        raise ValueError(f"invalid recorded workspace: {path}")
                    validate_record(record, path, workspace)
                    if hashlib.sha256(workspace.encode()).hexdigest() != path.parent.name:
                        raise ValueError(f"record workspace/cache key mismatch: {path}")
                    if not local and record.get("node_id") not in (None, name):
                        raise ValueError(f"record node/source mismatch: {path}")
                    if record.get("task_uid") != task_uid:
                        continue
                    row = timeline_row(record, name, local)
                    key = (record.get("node_id") or ("source", name, str(root)), record["id"])
                    if key in seen:
                        previous, previous_row = seen[key]
                        if previous == record:
                            continue
                        previous_row["conflict"] = row["conflict"] = True
                        result["warnings"].append(f"conflicting copies of command run: {record['id']}")
                    else:
                        seen[key] = (record, row)
                    result["runs"].append(row)
                    if row["log"]["availability"] == "missing":
                        result["warnings"].append(f"retained log missing for command run: {record['id']}")
                except (OSError, ValueError, UnicodeError) as error:
                    result["warnings"].append(str(error))
        except (OSError, ValueError) as error:
            status["status"] = "unavailable"
            result["warnings"].append(f"source {name}: {error}")
    result["runs"].sort(key=lambda row: (
        row["started_at"], row.get("node_id") or row["source"], row["command_run_id"],
    ))
    result["incomplete"] = bool(result["warnings"])
    return result


def display_text(text):
    return "".join(character for character in text if character.isprintable())


def summary_parts(records):
    latest = {}
    for record in records:
        latest.setdefault(record["label"], record)
    running = [record for record in records if record["state"] == "running"]
    failed = [record for record in latest.values() if record["state"] in {"failed", "timed_out"}]
    unknown = [record for record in latest.values() if record["state"] == "unknown"]
    chosen = (running or failed or unknown or records)[0]
    return chosen, running, failed, unknown


def summary(records, badge=False):
    if not records:
        return ""
    chosen, running, failed, unknown = summary_parts(records)
    # On a tab, success is the expected outcome and says nothing: a tab only badges what wants a
    # look. The right-hand summary still shows `<label> PASS` for the focused worktree.
    if badge and chosen["state"] == "passed" and not failed and not unknown:
        return ""
    state = DISPLAY_STATES[chosen["state"]]
    text = state if badge else f"{display_text(chosen['label'])[:24]} {state}"
    if chosen["state"] == "running":
        text += str(len(running)) if badge and len(running) > 1 else ""
        text += f" {int(chosen['duration'])}s" if not badge else ""
        if len(running) > 1 and not badge:
            text += f" +{len(running) - 1}"
    elif chosen["state"] in {"failed", "timed_out"} and not badge:
        text += f" {chosen['exit_code']}"
    if failed and chosen["state"] not in {"failed", "timed_out"}:
        text += f" !{len(failed)}"
    if unknown and chosen["state"] != "unknown":
        text += f" ?{len(unknown)}"
    return text


def tmux_summary(records, badge=False):
    text = summary(records, badge)
    if not text:
        return ""
    chosen, running, failed, unknown = summary_parts(records)
    color = "#f7768e" if failed else (
        "#e0af68" if unknown or chosen["state"] == "cancelled" else (
            "#7dcfff" if running else "#9ece6a"
        )
    )
    if os.environ.get("BN_TMUX_THEME") == "light":
        # tmux.conf passes its theme; these are the Tokyo Night Day counterparts.
        color = {"#f7768e": "#f52a65", "#e0af68": "#8c6c3e",
                 "#7dcfff": "#007197", "#9ece6a": "#587539"}[color]
    return f"#[fg={color}] {text.replace('#', '##')} #[default]"


def find_record(cwd, identifier):
    if not RUN_ID.fullmatch(identifier):
        raise ValueError("invalid run id")
    for record in read_records(cwd):
        if record["id"] == identifier:
            return record
    raise ValueError(f"run id not found in this worktree: {identifier}")


def rerun(record):
    if record["state"] == "running":
        raise ValueError("command is still running")
    if record.get("cleanup_complete") is False:
        raise ValueError("command cleanup is incomplete; refusing to rerun")
    if workspace_path(record["cwd"]) != Path(record["workspace"]):
        raise ValueError("original working directory no longer belongs to this workspace")
    if record.get("task_uid") != (os.environ.get("BN_CMD_TASK_UID") or None):
        raise ValueError("ambiguous rerun task attribution: explicitly select the original task UID")
    environment = dict(os.environ)
    for key in ("attempt_id", "session_id", "verification_run_id"):
        variable = CORRELATION_ENV[key]
        if environment.get(variable) == record.get(key):
            environment.pop(variable, None)
    timeout = record.get("timeout_seconds")
    timeout_args = ["--timeout", str(timeout)] if timeout is not None else []
    return subprocess.run(
        [sys.executable, str(Path(__file__).with_name("run.py")),
         "--label", record["label"], "--interval", str(record["interval"]),
         "--idle-after", str(record["idle_after"]), *timeout_args, "--", *record["command"]],
        cwd=record["cwd"], env=environment,
    ).returncode


def show_logs(record):
    with Path(record["log"]).open("rb") as log:
        shutil.copyfileobj(log, sys.stdout.buffer)
    return 0


def pick(cwd):
    if not shutil.which("fzf"):
        raise ValueError("fzf is not installed; use --json, --logs or --rerun")
    while True:
        records = read_records(cwd)
        if not records:
            print("No command runs in this worktree. Press Enter to close.")
            input()
            return 0
        rows = "\n".join(
            f"{record['id']}\t{display_text(record['label'])[:40]} "
            f"{DISPLAY_STATES[record['state']]} {record['duration']:.1f}s"
            for record in records
        )
        selected = subprocess.run(
            ["fzf", "--reverse", "--delimiter", "\t", "--with-nth", "2",
             "--header", "Command runs: Enter inspects, Esc closes"],
            # Only the selection is captured: some fzf builds draw their UI on stderr, and a
            # captured stderr leaves the popup blank.
            input=rows, stdout=subprocess.PIPE, text=True,
        )
        if selected.returncode in (1, 130):
            return 0
        if selected.returncode:
            raise ValueError(f"fzf exited with status {selected.returncode}")
        record = find_record(cwd, selected.stdout.split("\t")[0])
        print(f"\n{display_text(record['label'])}: {DISPLAY_STATES[record['state']]}")
        print(f"cwd: {display_text(record['cwd'])}")
        print(f"command: {display_text(shlex.join(record['command']))}")
        print(f"log: {display_text(record['log'])}")
        print("l: logs | r: rerun with current environment | Enter: back | q: close")
        action = input("> ").strip().lower()
        if action == "q":
            return 0
        if action == "l":
            if shutil.which("less"):
                subprocess.run(["less", "--", record["log"]], check=True)
            else:
                show_logs(record)
                input("\nPress Enter to return.")
        elif action == "r":
            if input("Run this command again? [y/N] ").strip().lower() == "y":
                code = rerun(find_record(cwd, record["id"]))
                input(f"\nExited {code}. Press Enter to return.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--json", action="store_true", help="list this workspace's runs as JSON")
    modes.add_argument("--status", action="store_true", help="compact summary")
    modes.add_argument("--badge", action="store_true", help="short window-tab summary")
    modes.add_argument("--logs", metavar="ID", help="print a run's retained output")
    modes.add_argument("--rerun", metavar="ID", help="rerun original argv/cwd in the current environment")
    modes.add_argument("--pick", action="store_true", help="interactive logs/rerun picker")
    parser.add_argument("--tmux", action="store_true", help="escape and color status for tmux")
    parser.add_argument("--path", default=".", help="workspace or subdirectory (default: cwd)")
    parser.add_argument("--timeline", metavar="TASK_UID", help="read retained runs for an immutable task UID")
    parser.add_argument("--source", action="append", default=[], metavar="NODE=RUNS_ROOT",
                        help="include an existing offline/mounted record root (timeline only)")
    args = parser.parse_args()
    if args.source and args.timeline is None:
        parser.error("--source requires --timeline")
    if args.timeline is not None and (
        args.status or args.badge or args.logs is not None or args.rerun is not None
        or args.pick or args.tmux
    ):
        parser.error("--timeline supports only --json and --source")
    try:
        if args.timeline is not None:
            result = read_timeline(args.timeline, args.source)
            if args.json:
                print(json.dumps(result))
            else:
                for row in result["runs"]:
                    print(f"{display_text(row.get('node_id') or row['source'])}:"
                          f"{row['command_run_id']}  {DISPLAY_STATES[row['state']]}  "
                          f"{row['duration']:.1f}s  log: {display_text(row['log']['path'])}")
                print("Coverage: retained records in listed sources only; clocks may differ; "
                      "running liveness is unknown.")
                for source in result["sources"]:
                    print(f"source {display_text(source['name'])}: {source['status']}")
            for warning in result["warnings"]:
                print(f"runs: {display_text(warning)}", file=sys.stderr)
            return 1 if result["incomplete"] else 0
        if args.logs:
            return show_logs(find_record(args.path, args.logs))
        if args.rerun:
            return rerun(find_record(args.path, args.rerun))
        if args.pick:
            return pick(args.path)
        records = read_records(args.path)
        if args.status or args.badge:
            render = tmux_summary if args.tmux else summary
            print(render(records, args.badge), end="")
        elif args.json:
            print(json.dumps(records))
        else:
            for record in records:
                print(f"{record['id']}  {display_text(record['label'])}  "
                      f"{DISPLAY_STATES[record['state']]}  {record['duration']:.1f}s")
        return 0
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"runs: {error}", file=sys.stderr)
        if args.status or args.badge:
            print("RUNS ERROR", end="")
        if args.pick and sys.stdin.isatty():
            try:
                input("Press Enter to close.")
            except (EOFError, KeyboardInterrupt):
                pass
        return 1
    except (EOFError, KeyboardInterrupt):
        return 130


if __name__ == "__main__":
    sys.exit(main())
