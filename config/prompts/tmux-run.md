---
name: tmux-run
description: "Run long-running or interactive commands in tmux, leaving short commands in the session. Use for long builds or installs, nvim, servers, or interactive agents."
when: Commands expected to take more than ~30s, running servers, or commands needing user interaction such as nvim.
keywords: [tmux-run, tmux, run, commands, visible, pane, instead, hidden, tool, calls, drive, long-running, heartbeat, progress, inactivity]
---
Run short commands directly in the session. Reserve a visible tmux pane for long-running jobs
and commands that need user interaction. The user can watch a long job, answer prompts, use an
editor, or stop a server without interrupting the agent.

## The rule

Use a tmux side pane only when the command **is expected to take more than ~30 seconds, stays
running, or needs user interaction**. Side effects, network access, and being a newly written
script do not by themselves justify opening a pane.

Use the side pane for:

- Long builds, installs, clones, migrations, test suites, or other jobs taking more than ~30 seconds.
- Servers and watchers that stay running.
- Interactive editors and TUIs such as nvim, or commands needing credentials or user confirmation.
- Interactive agents the user needs to watch or steer.

Keep in the normal tool call:

- `ls`, `cat`, `grep`, `git status`, `git diff`, `git log`, `--help`, `--version`.
- Reading a file to decide what to do next.
- Short non-interactive tests, builds, installs, scripts, and git operations.

Default to the session for short non-interactive commands. Use a pane when the expected duration
or interaction requires it, not just because a command changes files.

Write the command so it doesn't prompt unnecessarily — check before escalating (`dpkg-query` before
`sudo apt install`, "is it already installed" before installing). A needless prompt is not just
noise: it buries the one prompt that does matter, and it turns a re-runnable script into one that
stalls waiting for a password it never needed.

## Long-running jobs — the whole workflow

A build, a clone, an install, a test suite. Minutes to hours. **You do not sit and wait for these
in the foreground.** Start it beside you, say where it is, keep working, and await its completion
in the background. One script does the mechanics:

```bash
B=~/.config/bn/repo/config/workflow/bin/tmux-bang.sh
$B --no-confirm --wait --cwd <dir> 'workspan cmd run -- cargo test'
```

Run that with the harness's background execution and wait once on it. It splits **your** pane
(`$TMUX_PANE`, never the session's active pane) without stealing focus, retries if tmux refuses the
split, logs the output under `script(1)`, signals a tmux channel when the command ends, and with
`--wait` prints the log tail and exits with the command's code. It prints `pane=`, `log=`, `exit=`,
`channel=` first. The pane closes when the command ends, pass or fail: read the log, not the pane.
`--window NAME` opens a named window instead.

What is still yours:

- **Pane or window.** A pane beside you by default. A window only when the job outlives the
  conversation (a dev server you will use tomorrow) or a third pane would be unreadably narrow.
  Say which you chose.
- **Say where it is, in one line** — "building in the pane beside this one, ~4 min" — and move on.
  Do not narrate progress you have not checked.
- **Wrap long batch jobs in `workspan cmd run -- <command...>`** (`-- --label "<stage>" --` to name
  the stage). It adds a heartbeat every 60s and warns after 180s without output; a warning means
  progress is unknown, not that it hung. Leave editors and TUIs unwrapped.
- **Keep working** on anything that does not depend on the job.
- **Read the outcome and report it**, failures included: `grep -E '^(error|test result)'` the log
  rather than paging it. Do not scrape pane scrollback.
- **workspan itself:** build and test the worktree-local binary to try a change. `workspan build
  build-to-local` replaces the live installation; run it only with explicit approval.

A persistent service is different: the script's completion signal fires only when it exits. Check
readiness with a concrete probe (its port, a health endpoint) and keep its supported stop handle or
recorded PID.

## Commands that need the user

Anything you would otherwise hand back as `! <command>` (sudo, a login, a confirmation) runs in the
same script without `--no-confirm`:

```bash
~/.config/bn/repo/config/workflow/bin/tmux-bang.sh --wait 'sudo pacman -S --needed foo'
```

It shows the command and runs it only after the user answers `y` (a refusal exits 125; never send
that answer yourself), and on failure holds the pane until they press Enter. Tell the user which
pane is waiting on them. Inside it, a plain `sudo` runs as `sudo -A` with `bn-askpass`, which reads
the password from 1Password (`op read`, one system-auth approval per pane, valid 10 minutes idle and
12 hours at most), falling back to a hidden tty prompt. The item is
`op://Private/sudo-<hostname>/password` unless `~/.config/bn/sudo-op-ref` or `$BN_SUDO_OP_REF`
names another. Without tmux the script exits 2: hand the command back as `! <command>`.

Never collect passwords yourself, run `op read` on a secret, bypass a denied request with another
elevation mechanism, or retry a timed-out prompt unchanged.

## Ways this goes wrong

Each of these produced a confident, wrong status report. The script avoids the first three; they
matter when you drive tmux by hand (other agents, below):

- **Using a pane id that never came back.** `split-window`/`new-window` can fail on an index race
  between agents; `-P` then prints nothing and the next `-t ""` call answers about somebody else's
  pane. Check the id is non-empty before using it.
- **Anchoring on the session instead of your own pane.** Bare `display-message -p '#S'` answers for
  the session's active pane. Anchor on `$TMUX_PANE`.
- **Stale markers.** Grepping scrollback for `--- done ---` matches your own echoed command or the
  previous run's marker. Wait on a channel or an exit file, never on text you typed.
- **Matching command text.** `pgrep -f "<pattern>"` matches your own command line. Match on a PID, a
  port, or a file.
- **Piping through `tail` or `less`.** It buffers until exit; a server never exits, so the pane
  stays blank. Never pipe a long job's output.
- **Chaining sleeps.** Use the harness's background wait, not repeated sleep-and-check.
- **Killing only the parent.** Grandchildren survive and block the next attempt. Stop an owned job
  through its stop handle or recorded PIDs and verify they exited; never kill by name or pattern.

## Beyond one pane: locks, queries, other agents

### Serialising work across worktrees

The pool's worktrees share one git stash stack and one machine. Where two sessions can collide over
something with a single global slot — a stash push/pop above all — take a **server-wide lock**
instead of inventing a lockfile:

```bash
tmux wait-for -L stash        # blocks until whoever holds it releases
git stash push -u -m "$tag"
tmux wait-for -U stash        # release it
```

`-L` locks the channel, `-U` unlocks it, and every client on this tmux server queues on the same
name. Same primitive as the job signal above, used for exclusion instead of completion. The lock
lives in the tmux server, so it protects you against concurrent sessions but evaporates if the
server dies — it is not a crash-safe lock.

### tmux as a query surface

Format strings turn the server into a table. One call answers questions that otherwise cost a
dozen.

```bash
# everything running on this machine, one line per pane
tmux list-panes -a -F '#{session_name}:#{window_name} #{pane_id} #{pane_current_command} dead=#{pane_dead}'

# every dead pane anywhere — the cleanup queue
tmux list-panes -a -f '#{pane_dead}' -F '#{pane_id} #{pane_title}'

# which windows have unseen output
tmux list-windows -a -F '#{session_name}:#{window_name} activity=#{window_activity_flag}'
```

Useful fields: `pane_id window_id pane_title pane_dead pane_dead_status pane_pid
pane_current_command pane_current_path session_name window_name window_activity_flag`.

### Independent agents in other sessions

These launch and placement rules apply to standalone workspan workers. Ordinary Copilot fleet /
Claude subagents use the harness's native delegation tools and do not require a separate
tmux session or `workspan dispatch`. Their long-running commands still follow the command-routing
rule above.

An agent is a long-running job with opinions. It goes where the model says it goes — **another
repo's session, in that branch's window** — because that placement is the only reason
`workspan agent live`, the tab badges, the steer path and the kill path can find it at all. A hand-rolled
`tmux new-session` gets you an agent no tool can see.

**Launch through `workspan dispatch`**, which leases a worktree, supplies the task packet, and
opens the window in the right session:

```bash
workspan dispatch --repo <repo> --agent claude "<what to do>"     # a ship task
workspan dispatch --repo <repo> --agent claude --skill investigate "<what to find out>"
```

`workspan agent launch` is the same chokepoint when you are already in the worktree. Both record
the harness session in execution state, which makes resume, steering and the dashboard work.

**Find them.**

```bash
workspan agent live --json      # every agent: target, state, health, session_id, idle_secs
workspan agent supervise        # the same fleet, flagged for stuck
```

`target` is `repo:branch` — the handle for everything below.

**Read them.**

```bash
workspan agent pane <repo:branch> --lines 60     # live tail of its pane
workspan agent activity <session_id> --limit 40  # its transcript — works after the window closed
workspan agent prompt <repo:branch>              # the dialog it is blocked on, options and meanings
```

Raw tmux works too, but its targeting will hand you the wrong agent if you let it. **`=` anchors
only the part it precedes**, so `=repo:branch` pins the session and leaves the *window* matching by
prefix: with no window named `main`, `=workspan:main` cheerfully resolves to `main-stale`. Anchor both
halves:

```bash
tmux capture-pane -p -t '=<repo>:=<branch>' -S -80
```

With the window anchored, a miss is a real error — `capture-pane`, `list-panes` and `list-windows`
all exit 1 with `can't find window: <name>`, which is what you want: a target that names no window
should fail rather than answer.

**`display-message` is the exception, and it is the one people reach for.** With no `main` beside a
`main-stale`, `capture-pane -t '=workspan:=main'` exits 1, while `display-message -p -t '=workspan:=main'`
prints the session's *current* window and exits 0. So never test a window's existence with
`display-message`; ask something that fails:

```bash
tmux list-panes -t "=<repo>:=<branch>" -F '#{pane_id}' >/dev/null 2>&1 \
  || { echo "no window for <repo>:<branch>"; exit 1; }
```

`workspan agent pane` is the better call regardless: it joins the target against recorded agent state
rather than guessing from window names, and since workspan #1264 it anchors both halves too, so it
reports `no such window` instead of quoting a same-prefixed neighbour.

**Steer them.**

```bash
workspan agent send <repo:branch> "<message>"            # delivers and returns the reply
workspan agent send <repo:branch> "<message>" --detach   # fire-and-forget; it reports via workspan agent done
workspan agent answer <repo:branch> <option>             # resolve a blocked dialog, verified
workspan agent instruct <repo:branch> "<standing rule>"  # persists in execution state across relaunches
workspan agent kill <repo:branch>                        # process tree, window, lease and pool slot
```

Prefer these over raw keystrokes. They verify delivery, and `kill` actually frees the slot instead
of closing a window and leaving the harness reparented and running.

### Driving a harness TUI by hand

Only when the `workspan agent` path is unavailable. Sending text to a TUI is not sending text to a shell,
and the failures are quiet ones — measured on Claude Code v2.1.260 / tmux 3.6, 2026-09-04:

**Paste as a block, never key by key.** An autosuggest or highlight TUI mangles a char-by-char
`send-keys`.

```bash
printf '%s' "$msg" | tmux load-buffer -b steer -
tmux paste-buffer -d -b steer -t "$pane"
```

**Submitting is harness-specific, and the obvious combination is the broken one.** `Escape`
followed immediately by a raw CR (`send-keys -H 0d`) does **not** submit in Claude Code: the two
arrive together, get read as Alt+Enter, and insert a newline. The text sits in the input box
looking exactly like a message you sent. Any of these do submit:

```bash
tmux send-keys -t "$pane" Enter                    # named key
tmux send-keys -t "$pane" -H 0d                    # raw CR, with no Escape before it
tmux send-keys -t "$pane" Escape; sleep 0.4; tmux send-keys -t "$pane" -H 0d
```

workspan's own steer sends the raw CR because Copilot's compose TUI needs it. So do not pick one and
trust it — **send, then verify the box emptied**, and escalate to the other key if it did not:

```bash
box=$(tmux capture-pane -p -t "$pane" -S -5 | grep '❯' | tail -1 \
      | sed 's/\xc2\xa0/ /g; s/^[[:space:]]*❯//; s/[[:space:]]*$//')
[ -z "$box" ] || tmux send-keys -t "$pane" Enter      # still in the box — escalate
```

The `sed` is load-bearing. Claude Code pads its empty input box with **U+00A0**, a non-breaking
space, so the obvious `grep -qE '❯ +$'` never matches an idle box and reports every message as
unsent. Normalise the NBSP, strip the prompt and the padding, and *then* ask whether anything is
left.

**A fresh agent pane does not open on an input box.** Claude Code asks whether it should trust an
unfamiliar directory first. A readiness check that greps for `❯` matches *the dialog's own cursor*,
reports ready, and feeds your prompt to the dialog as a menu answer. Wait for the REPL's status
line (`? for shortcuts`), and read a dialog with `workspan agent prompt` rather than firing digits at it.

## Rules that keep this honest

- **Close every pane you opened as soon as its work is done.** One-shot commands exit on their
  own. An interactive agent or shell does not: when the task is finished and its result is saved
  or read, send `/exit` (or `exit`), confirm the pane is gone with `tmux list-panes -t "$TMUX_PANE"
  -F '#{pane_id}'`, and only then `tmux kill-pane -t "$job"` if it is still there. Never leave a
  finished pane for the user to tidy. Closing is part of the job, so do it in the same turn that
  reports the result.

- **Never start an agent in non-interactive mode in a pane.** `copilot -p`, `claude -p`, or any
  `--print`/`--prompt` form, and anything piped through `tee`, prints nothing until it exits, so the
  pane stays dark and looks hung (measured: 90s of blank pane). Start the agent interactively
  (`copilot`, `claude`), then deliver the prompt with `tmux send-keys` after the UI is up, and
  watch it live. Tool access in a fresh `-p` session also differed from an interactive one (the
  Teams MCP tools were missing). If output must be kept, read the session transcript, not a pipe.
- **Never send keys to a busy or prompting pane.** Open a window instead.
- **Never send secrets through `send-keys`.** It lands in scrollback and in tmux's buffers. If a
  command needs a token or password, run it in a visible pane and let the *user* type it — say
  plainly which window is waiting and what it wants.
- **Interactive prompts belong to the user.** Do not auto-answer a credential or confirmation
  prompt on their behalf.
- **A prompt may not be in the pane at all.** A Windows credential manager, a GUI auth dialog or a
  browser flow surfaces *outside* tmux — the pane just sits there looking hung. Before reporting a
  stall, check whether something is genuinely waiting (a live child process, `tasklist.exe` showing
  a dialog) and tell the user **where** to look.
- **Stop jobs before closing panes.** Closing a pane or window can kill its foreground job while
  leaving child processes behind. Use the owned job's shutdown method, supported stop handle, or
  recorded PIDs, await termination without polling, verify it stopped, then clean up the
  pane/window you opened. Never kill processes by name or pattern.
- **Report the real outcome**, including failures and non-zero exits. Use the saved log and exit
  status; if either shows failure, report it.
- **Don't run in tmux and then also run it yourself** in a tool call. Pick one.
- **Say where it is.** For a job pane, "beside this one"; for a window, name it (`repo-clone`,
  `test-run`) so the user can find it.

## When there is no tmux

If `$TMUX` is unset, tmux isn't installed, or `tmux list-panes` fails, fall back to the normal tool
call and say once that you're doing so. Don't create a server just to run one command.
