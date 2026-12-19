//! `workspan`'s shell and tmux surface — the commands the tmux config, the status bar and the shell
//! wrappers call, plus the note-editing verbs a person types by hand.
//!
//! Split out of `cli.rs`, following the one-subcommand-enum-per-file
//! convention its siblings already use.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum CmdShellUi {
    /// The per-worktree nvim: show it as a pane beside your work, park it without killing it, or
    /// report where it is. Replaces the disposable `prefix e` popup, whose only exit was quitting
    /// nvim — here the pane hides into a detached hold session, so buffers, undo and LSP survive.
    Edit {
        // Boxed: this payload is an order of magnitude larger than any other variant here, and an
        // unboxed one would make every `CmdShellUi` value carry its footprint.
        #[command(subcommand)]
        action: Box<crate::edit::EditCmd>,
    },
    /// One-line task/execution status badge for the tmux status bar.
    /// Resolves from the given path (tmux passes #{pane_current_path}) or cwd.
    TmuxStatus { path: Option<String> },
    /// Render the cached mesh segment without consulting peers.
    TmuxTunnels,
    /// Native command history for tmux. Never invoke a project command on a status repaint.
    #[cfg(unix)]
    TmuxRuns {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Open a copy-mode selection from stdin relative to the source pane.
    TmuxSelection {
        pane: String,
        #[arg(value_parser = ["open", "editor", "search"])]
        action: String,
        engine: Option<String>,
    },
    /// Save this server's layout privately, including history when requested by tmux.
    #[cfg(unix)]
    TmuxSave {
        /// Respect the configured save interval, as in the status bar.
        #[arg(long)]
        periodic: bool,
        /// Do not display a save notification.
        #[arg(long)]
        quiet: bool,
    },
    /// Restore missing sessions and windows, keeping live panes and user edits.
    #[cfg(unix)]
    TmuxRestore {
        /// Respect startup opt-outs and claim recovery once per server.
        #[arg(long)]
        startup: bool,
        /// Delayed agent recovery when the server had no saved layout.
        #[arg(long, hide = true, conflicts_with = "startup")]
        fallback: bool,
    },
    #[cfg(unix)]
    #[command(hide = true)]
    TmuxReplay { token: String },
    /// Toggle private logging or capture the screen or history of a single pane.
    #[cfg(unix)]
    TmuxLog {
        #[arg(value_parser = ["toggle", "screen", "history", "times", "record"])]
        action: String,
        pane: String,
        #[arg(hide = true)]
        stamp: Option<String>,
    },
    /// Fuzzy-find words, paths, URLs and lines from the source pane's history.
    #[cfg(unix)]
    TmuxExtract {
        pane: String,
        /// Open the picker on this tmux client instead of the current terminal.
        #[arg(long)]
        client: Option<String>,
    },
    /// Show letter hints for visible paths, URLs and IDs in the source pane.
    #[cfg(unix)]
    TmuxHints {
        pane: String,
        #[arg(long)]
        client: Option<String>,
    },
    /// Copy stdin to the system clipboard, or paste to stdout or a specific pane.
    #[cfg(unix)]
    TmuxClipboard {
        #[arg(value_parser = ["copy", "paste"])]
        action: String,
        pane: Option<String>,
    },
    /// Run a picker or an optional tool inside a popup, keeping missing-tool errors visible.
    #[cfg(unix)]
    TmuxPopup {
        #[arg(value_parser = ["workspan", "lazygit", "yazi", "btop", "lazydocker", "lazysql", "k9s", "nvim"])]
        tool: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Name a newly created numbered session after its repository.
    #[cfg(unix)]
    TmuxNameSession { id: String },
    /// Review tracked changes against main in a popup or opt-in floating pane.
    #[cfg(unix)]
    TmuxDiff {
        #[arg(required_unless_present_any = ["codespace", "codespace_v1"])]
        pane: Option<String>,
        #[arg(long, requires = "pane")]
        client: Option<String>,
        /// Pick an SSH alias and review a Codespace checkout with a compatible peer.
        #[arg(long, conflicts_with_all = ["pane", "codespace_v1"])]
        codespace: bool,
        #[arg(long, hide = true, conflicts_with = "pane")]
        codespace_v1: Option<std::path::PathBuf>,
    },
    /// Refresh pane labels on existing split windows after a config reload.
    #[cfg(unix)]
    TmuxBorders,
    /// Move this client to its previous or next session, then close the original by ID.
    #[cfg(unix)]
    TmuxClose { session: String, client: String },
    /// Launch an agent in the current pane, then hand the terminal back to a shell.
    #[cfg(unix)]
    TmuxAgentShell {
        #[arg(value_parser = ["copilot", "claude"])]
        agent: String,
    },
    /// Report tmux sessions that name no repository on this machine, and with `--force` kill them.
    /// workspan opens a session per repo and a window per worktree; anything else is left over from an
    /// older layout or made by hand. Dry run by default. Never automated — killing a session is
    /// reclamation, which stays in your hands (see the note in config/crons.toml).
    ///
    /// Spared whatever they are called: `_bn_edit` and other `_`-prefixed storage sessions,
    /// `host:<alias>` remote attachments, anything with a client attached, a pane running something
    /// other than a shell, or a live workspan agent.
    TmuxPrune {
        /// Actually kill them (default: report only).
        #[arg(long)]
        force: bool,
    },
    /// Drop non-repository sessions from a tmux-resurrect snapshot, in place. Wired to resurrect's
    /// `post-save-layout` hook, so an orphan session stops being restored after a reboot without
    /// anything having to kill it. Fails open: an unreadable file or an unreadable project root
    /// leaves the snapshot untouched.
    TmuxSnapshotFilter {
        /// The state file resurrect just wrote (the hook passes it).
        path: String,
    },
    /// Themed git segment for the tmux status bar (replaces workflow/bin/bn-git-status.sh):
    /// `⎇ <branch> ↑ahead ↓behind ●dirty` from one `git status --porcelain=v2 --branch`.
    /// Resolves from the given path (tmux passes #{pane_current_path}) or cwd; silent outside
    /// a git repo so the segment collapses. Served from a short-lived cache; a stale entry is
    /// printed at once and refreshed by a detached `--refresh` run.
    TmuxGit {
        path: Option<String>,
        /// Internal: recompute the cached segment for `path` (the detached background refresh).
        #[arg(long, hide = true)]
        refresh: bool,
    },

    /// Global attention tally for the tmux status bar (replaces
    /// workflow/bin/bn-attention-count.sh): counts windows `waiting` (an agent needs you) and
    /// `ready`/done across ALL sessions, amber→red once something has waited 15+ min. Silent
    /// when all quiet so the bar stays clean.
    TmuxAttnCount,
    /// Mark a finished window: from the global alert-silence hook when a watched window goes
    /// quiet, from the pane-died / pane-exited hooks when its pane exits, or from tmux 3.8's
    /// pane-command-finished when a command in a watched window returns to the prompt. Sets @bn_done (✓, or
    /// ✗ for a non-zero exit), clears monitor-silence, and fires a best-effort desktop toast.
    TmuxDoneBadge {
        /// The tmux window id (`#{hook_window}`) to badge.
        window: String,
        /// The pane's exit status, as `pane-died` passes it (`#{pane_dead_status}`). Omit it for
        /// the silence watch.
        #[arg(long)]
        status: Option<String>,
        /// Called from `pane-exited`: the pane is already gone, so its status is unknown and only
        /// a watched window is badged.
        #[arg(long, conflicts_with = "status")]
        exited: bool,
        /// Called from `pane-command-finished` (tmux 3.8, OSC 133): the pane is still alive and
        /// `--status` is the command's exit status. Only a watched window is badged.
        #[arg(long, conflicts_with = "exited")]
        command: bool,
    },
    /// Orchestration roll-up popup (bound to prefix S; replaces workflow/bin/tmux-cockpit.sh):
    /// in-flight windows across every session (agent state / silence-watch), fleet health
    /// (`agent supervise`), and the workspan cross-branch summary. Waits for Enter before closing.
    TmuxCockpit,
    /// The optional second status row (toggled by prefix b): windows whose agent wants a
    /// human, a working count and today's goal progress, as one line of tmux markup.
    TmuxRow {
        /// Explicitly refresh the mesh directory instead of rendering the cached row.
        #[arg(long)]
        refresh_mesh: bool,
    },
    /// Focus mode (prefix Z): `start <mins>` shows a countdown and replaces the second row,
    /// `stop` ends it now, `end --until <epoch>` is the scheduled end. Ending shows a summary.
    TmuxFocus {
        /// start | stop | end
        action: String,
        /// Minutes, for `start` (default 25).
        mins: Option<u64>,
        /// The focus end this call was scheduled for (`end` only).
        #[arg(long)]
        until: Option<i64>,
    },
    /// The focused worktree's PR number and CI state for the status bar (`#45 ✓`), from a cache
    /// a detached `--refresh` keeps under a minute old; never calls gh on the bar's own path.
    TmuxPr {
        /// The pane's current path.
        path: String,
        /// Fetch from gh and rewrite the cache (what the bar call spawns).
        #[arg(long)]
        refresh: bool,
    },
    /// Peek at an agent's screen and reply without leaving your window (prefix a; right-click a
    /// second-row item). Defaults to the window prefix Tab would jump to.
    TmuxPeek {
        /// Window id (`@12`) to peek at.
        #[arg(long)]
        window: Option<String>,
        /// Send this one key (Enter or Escape) to the agent's pane instead of opening the popup.
        #[arg(long)]
        key: Option<String>,
    },
    /// Curated keybinding cheat-sheet popup (bound to prefix ?; replaces
    /// workflow/bin/tmux-help.sh). The workflow bindings worth remembering, grouped. Waits for
    /// Enter before closing.
    TmuxHelp,
    /// How often each curated tmux binding was pressed, read from the key log the `tmux-keylog`
    /// job drains out of tmux's message log every 5 minutes. Bindings never pressed show `never`.
    TmuxKeys {
        /// How far back to count, e.g. `7d`, `36h` (default 7d).
        #[arg(long)]
        since: Option<String>,
    },

    /// Icon-vocabulary cheatsheet: every Nerd Font glyph workspan uses (name, codepoint, meaning)
    /// plus a mock of the two tmux status rows. If a row shows tofu/blanks, your font is
    /// missing the glyph. The mirrors listed in bn-core/src/glyph.rs must match this set.
    Glyphs,
    /// Push the current task's counts into per-window tmux options (@bn_todos, @bn_blockers)
    /// so the window list can decorate cheaply. Decorates the window workspan ran in;
    /// `workspan tmux-reconcile` sweeps them all.
    TmuxSync,
    /// Restore the window -> worktree link (@bn_repo/@bn_branch) across every window and refresh
    /// their task badges: window options do not survive a tmux-resurrect restore, and badges are
    /// otherwise written only to the window workspan ran in. Stamps only where a window's name agrees
    /// with the branch its pane is on; drift is reported, never guessed. Idempotent.
    TmuxReconcile {
        /// Print the decisions and pending writes without touching tmux.
        #[arg(long)]
        dry_run: bool,
    },
    /// Set the live agent-activity decoration on the calling pane's window via the
    /// @bn_agent option. Driven by Claude Code hooks: UserPromptSubmit -> working,
    /// Notification -> waiting, Stop -> done. `clear` blanks it. No-op outside tmux,
    /// I/O-free (no note read) so hooks stay fast. Takes precedence over @bn_done (the
    /// silence-watch fallback) in the status line and cockpit — see workflow/tmux.conf.
    TmuxAgent {
        /// working | waiting | done | clear
        state: String,
    },

    /// Cut a GitHub release end-to-end (#627): bump the semver from the last tag (default patch,
    /// `--bump major|minor|patch`), create + push the tag, and `gh release create` with notes
    /// rolled up from the PRs merged since the last tag. Gated + idempotent — refuses on a dirty or
    /// behind-`origin/main` tree, and never releases the same commit twice. Runs the local `workspan
    /// verify` gate first to confirm `main` is green (`--skip-verify` trusts the caller); `--dry-run`
    /// prints the tag + notes without touching git/GitHub.
    Release {
        /// Which semver component to bump: major | minor | patch (default: patch).
        #[arg(long)]
        bump: Option<String>,
        /// Print the tag + rolled-up notes without creating/pushing the tag or the release.
        #[arg(long)]
        dry_run: bool,
        /// Skip the local `workspan verify` gate (trust the caller that `main` is green).
        #[arg(long)]
        skip_verify: bool,
    },
}
