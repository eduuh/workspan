#!/usr/bin/env python3
"""Stream a foreground job without leaving a quiet command looking stuck."""
import argparse
import math
import os
from pathlib import Path
import queue
import selectors
import signal
import subprocess
import sys
import tempfile
import threading
import time

from runs import RunRecord


TERM_GRACE = 5
DRAIN_GRACE = 1
OBSERVATION_LIMIT = 1024 * 1024


class Output:
    def __init__(self):
        self.pending = queue.Queue(64)
        self.thread = threading.Thread(target=self.pump, daemon=True)
        self.thread.start()

    def pump(self):
        while True:
            item = self.pending.get()
            try:
                if item is None:
                    return
                sink, data = item
                try:
                    remaining = memoryview(data)
                    while remaining:
                        remaining = remaining[os.write(sink.fileno(), remaining):]
                except OSError:
                    pass
            finally:
                self.pending.task_done()

    def emit(self, sink, data):
        try:
            self.pending.put_nowait((sink, data))
            return True
        except queue.Full:
            return False

    def close(self, bounded):
        if not bounded:
            self.pending.join()
        try:
            self.pending.put_nowait(None)
        except queue.Full:
            return
        self.thread.join(DRAIN_GRACE if bounded else None)


def parse_groups(data, pgid):
    if not data or not data.isascii() or len(data) > OBSERVATION_LIMIT:
        return None
    alive = False
    for line in data.splitlines():
        fields = line.split()
        if len(fields) != 2 or len(fields[0]) > 10 or not fields[0].isascii() or not fields[0].isdecimal():
            return None
        group = int(fields[0])
        if group > 2147483647:
            return None
        if group != pgid:
            continue
        if (not fields[1] or fields[1][0] not in "RSDTtIZXUWPK"
                or any(c not in "<>+NLslXEVW" for c in fields[1][1:])):
            return None
        if fields[1][0] not in "ZX":
            alive = True
    return alive


def observe_group(pgid, command=("/bin/ps", "-axo", "pgid=,stat=")):
    child = None
    try:
        child = subprocess.Popen(
            command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, start_new_session=True,
        )
        os.set_blocking(child.stdout.fileno(), False)
        os.set_blocking(child.stderr.fileno(), False)
        data = bytearray()
        until = time.monotonic() + 1
        with selectors.DefaultSelector() as selector:
            selector.register(child.stdout, selectors.EVENT_READ)
            selector.register(child.stderr, selectors.EVENT_READ)
            while time.monotonic() < until:
                for key, _mask in selector.select(0.01):
                    chunk = os.read(key.fd, min(8192, OBSERVATION_LIMIT + 1 - len(data)))
                    if not chunk:
                        selector.unregister(key.fileobj)
                        continue
                    if key.fileobj is child.stderr:
                        return None
                    data.extend(chunk)
                    if len(data) > OBSERVATION_LIMIT:
                        return None
                if not selector.get_map():
                    if child.wait(timeout=max(0.001, until - time.monotonic())) != 0:
                        return None
                    return parse_groups(data.decode("ascii"), pgid)
        return None
    except (OSError, UnicodeError, subprocess.SubprocessError):
        return None
    finally:
        if child is not None:
            if child.poll() is None:
                try:
                    child.kill()
                except OSError:
                    pass
            child.wait()
            child.stdout.close()
            child.stderr.close()


def group_alive(pgid):
    if sys.platform.startswith("linux"):
        try:
            for entry in Path("/proc").iterdir():
                if not entry.name.isdecimal():
                    continue
                try:
                    fields = (entry / "stat").read_text().rsplit(")", 1)[1].split()
                    if int(fields[2]) == pgid and fields[0] not in ("Z", "X"):
                        return True
                except (FileNotFoundError, ProcessLookupError):
                    continue
            return False
        except (OSError, ValueError, IndexError):
            pass
    else:
        observed = observe_group(pgid)
        return True if observed is None else observed
    try:
        os.killpg(pgid, 0)
        return True
    except ProcessLookupError:
        return False
    except OSError:
        return True


def signal_group(pgid, signum):
    try:
        os.killpg(pgid, signum)
    except ProcessLookupError:
        pass
    except OSError:
        return False
    return True


def child_exited(child):
    # Keep the leader unreaped until group cleanup, preventing PGID reuse during escalation.
    return os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None


def positive_seconds(value):
    try:
        number = float(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("must be a positive finite number") from error
    if not math.isfinite(number) or number <= 0:
        raise argparse.ArgumentTypeError("must be a positive finite number")
    return number


def open_log(path):
    if path:
        path = Path(path).resolve()
        path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    else:
        cache = os.environ.get("XDG_CACHE_HOME") or str(Path.home() / ".cache")
        directory = Path(cache) / "bn" / "commands"
        directory.mkdir(parents=True, exist_ok=True)
        fd, path = tempfile.mkstemp(prefix="run-", suffix=".log", dir=directory)
        path = Path(path).resolve()
    return os.fdopen(fd, "wb"), path


def run(args, log, log_path):
    start = time.monotonic()
    last_output = start
    next_report = start + args.interval
    label = args.label or Path(args.command[0]).name
    child = None
    interrupted = None
    record = None
    timed_out = False
    cleanup_complete = False
    exit_signal = None
    finished = False
    output = Output()

    def report(action, code=None, idle=None, cancelled=False):
        nonlocal finished
        duration = time.monotonic() - start
        text = f"{action}: {label} | {duration:.1f}s elapsed | log: {log_path}"
        if code is not None:
            text += f" | exit {code}"
        if idle is not None:
            text += f" | WARNING: no output for {idle:.1f}s; progress unknown"
        output.emit(sys.stderr.buffer, (text + "\n").encode())
        if record is not None:
            try:
                record.update(
                    duration, code, cancelled or interrupted is not None,
                    timed_out=timed_out and code is not None, timeout_seconds=args.timeout,
                    signal=exit_signal, cleanup_complete=cleanup_complete if code is not None else None,
                )
            except OSError as error:
                print(f"run: could not record status: {error}", file=sys.stderr, flush=True)
        finished = code is not None

    def forward(signum, _frame):
        nonlocal interrupted
        interrupted = signum

    previous = {sig: signal.signal(sig, forward) for sig in (signal.SIGINT, signal.SIGTERM)}
    try:
        try:
            record = RunRecord(args, log_path)
        except (OSError, subprocess.SubprocessError) as error:
            print(f"run: could not record status: {error}", file=sys.stderr, flush=True)
        report("Starting")
        if args.timeout is not None and not sys.platform.startswith("linux") and observe_group(0) is None:
            output.emit(sys.stderr.buffer, b"run: execution deadlines require a reliable owned-group observer\n")
            cleanup_complete = True
            report("Finished", 126)
            return 126
        if interrupted is not None:
            code = 128 + interrupted
            cleanup_complete = True
            report("Finished", code)
            return code
        try:
            execution_start = time.monotonic()
            child = subprocess.Popen(
                args.command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                start_new_session=True,
            )
        except OSError as error:
            print(f"run: could not start {label}: {error}", file=sys.stderr, flush=True)
            code = 127 if isinstance(error, FileNotFoundError) else 126
            cleanup_complete = True
            report("Finished", code)
            return code

        deadline = execution_start + args.timeout if args.timeout is not None else None
        stopping_at = None
        killed_at = None
        drained_at = None
        blocked = False
        pending = []
        with selectors.DefaultSelector() as selector:
            selector.register(child.stdout, selectors.EVENT_READ, sys.stdout.buffer)
            selector.register(child.stderr, selectors.EVENT_READ, sys.stderr.buffer)
            while True:
                exited = child_exited(child)
                now = time.monotonic()
                alive = not exited or group_alive(child.pid)
                if stopping_at is None and (interrupted is not None or (
                        deadline is not None and now >= deadline and (alive or selector.get_map()))):
                    timed_out = interrupted is None
                    stopping_at = now
                    if alive:
                        if not signal_group(child.pid, interrupted or signal.SIGTERM):
                            report("Could not signal owned group; supervising cleanup")
                    if timed_out:
                        report("Timed out")
                if stopping_at is not None and killed_at is None and now >= stopping_at + TERM_GRACE:
                    if alive:
                        if not signal_group(child.pid, signal.SIGKILL):
                            report("Could not kill owned group; capacity retained")
                    killed_at = now
                if killed_at is not None and alive and now >= killed_at + DRAIN_GRACE and not blocked:
                    report("Blocked waiting for owned process cleanup")
                    blocked = True
                if not alive and drained_at is None:
                    drained_at = now
                if stopping_at is not None:
                    pending.clear()
                else:
                    pending = [item for item in pending if not output.emit(*item)]
                wait = min(0.1, max(0, next_report - time.monotonic()))
                events = selector.select(wait)
                for key, _mask in events:
                    if pending:
                        break
                    data = os.read(key.fd, 65536)
                    if not data:
                        selector.unregister(key.fileobj)
                        key.fileobj.close()
                        continue
                    last_output = time.monotonic()
                    log.write(data)
                    log.flush()
                    if stopping_at is None and not output.emit(key.data, data):
                        pending.append((key.data, data))
                if not alive and not pending and (not selector.get_map() or (
                        stopping_at is not None and now >= drained_at + DRAIN_GRACE)):
                    if selector.get_map():
                        log.write(b"\n[run: output drain truncated after owned process cleanup]\n")
                        log.flush()
                    cleanup_complete = True
                    break
                now = time.monotonic()
                if now >= next_report:
                    idle = now - last_output
                    action = "Blocked waiting for owned process cleanup" if killed_at else "Still running"
                    report(action, idle=idle if idle >= args.idle_after else None)
                    next_report = now + args.interval

        raw_code = child.wait()
        exit_signal = -raw_code if raw_code < 0 else None
        code = 124 if timed_out else raw_code if raw_code >= 0 else 128 - raw_code
        report("Finished", code, cancelled=raw_code < 0)
        return code
    finally:
        if child is not None:
            if not cleanup_complete:
                if group_alive(child.pid):
                    signal_group(child.pid, signal.SIGTERM)
                until = time.monotonic() + TERM_GRACE
                while group_alive(child.pid):
                    if time.monotonic() >= until:
                        signal_group(child.pid, signal.SIGKILL)
                    time.sleep(0.05)
                child.wait()
            child.stdout.close()
            child.stderr.close()
        if not finished:
            cleanup_complete = True
            report("Finished", 1, cancelled=interrupted is not None)
        for sig, handler in previous.items():
            signal.signal(sig, handler)
        if record is not None:
            record.close()
        output.close(args.timeout is not None or interrupted is not None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--label", help="stage name shown in status messages; defaults to the executable")
    parser.add_argument("--interval", type=positive_seconds, default=60, help="heartbeat seconds (default: 60)")
    parser.add_argument("--idle-after", type=positive_seconds, default=180, help="warn after seconds without output (default: 180)")
    parser.add_argument("--timeout", type=positive_seconds, help="execution deadline in seconds (default: unlimited)")
    parser.add_argument("--log", help="new log file; existing files are never overwritten")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.command[:1] == ["--"]:
        args.command = args.command[1:]
    if not args.command:
        parser.error("a command is required")
    if os.name != "posix":
        parser.error("this command requires a POSIX platform")
    try:
        log, path = open_log(args.log)
        with log:
            return run(args, log, path)
    except OSError as error:
        print(f"run: {error}", file=sys.stderr, flush=True)
        return 1


if __name__ == "__main__":
    sys.exit(main())
