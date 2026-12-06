//! `workspan glyphs` and the tmux statusline integration.
use crate::*;

/// `workspan glyphs` — render the whole icon vocabulary with names + codepoints, then a mock of the
/// one-row tmux status bar. A quick font check (tofu means your terminal font lacks the
/// glyph) and the canonical reference when syncing the tmux.conf / shell / nvim mirrors.
pub(crate) fn emit_glyphs() {
    use bn_core::glyph as g;
    let rows: &[(&str, &str, &str)] = &[
        (g::BELL, "BELL", "agent/item waiting on you"),
        (g::CHECK, "CHECK", "done"),
        (g::BAN, "BAN", "blocked / blocker / review holding you"),
        (g::GEAR, "GEAR", "working / auto mode"),
        (g::EYE, "EYE", "WAITING ON YOU section"),
        (g::CALENDAR, "CALENDAR", "TODAY / meetings"),
        (g::BOLT, "BOLT", "BREAKING section"),
        (g::TASKS, "TASKS", "YOUR WORK section"),
        (g::ENVELOPE, "ENVELOPE", "email"),
        (g::COMMENT, "COMMENT", "Teams/chat mention"),
        (g::PULL_REQUEST, "PULL_REQUEST", "a PR"),
        (g::TARGET, "TARGET", "focus block"),
        (g::PENCIL, "PENCIL", "open todos count"),
        (g::CLOCK, "CLOCK", "SLA / wait time / cron"),
    ];
    println!("workspan icon vocabulary — Nerd Font PUA, tinted by ANSI color\n");
    for (glyph, name, meaning) in rows {
        let cp = glyph.chars().next().map(|c| c as u32).unwrap_or(0);
        println!(
            "  {glyph}  {name:<13} U+{cp:04X}  {}",
            style::meta(meaning)
        );
    }
    println!("\nstatus-row mock (how the top bar reads):");
    // A picture of tmux's own status bar rather than bn's output vocabulary, so it interleaves
    // short runs and needs one thing the palette deliberately has no verb for: reverse video,
    // which is how tmux marks the active window. Both come off the same `ink`, so the mock still
    // goes plain under NO_COLOR like every other row.
    let ink = style::Ink::auto();
    let (r, y, gr, d) = (
        ink.open(style::Tone::Danger),
        ink.open(style::Tone::Warn),
        ink.open(style::Tone::Ok),
        ink.open(style::Tone::Meta),
    );
    let n = ink.close();
    let inv = if ink.is_on() { "\x1b[7m" } else { "" };
    println!(
        "  {inv} workspan {n}  1   2 {r}{}1{n} {d}{}2{n} {y}{}{n}   3 {gr}{}{n}   {d}│ ⎇ glyph-module {gr}●{n} {d}│{n} {y}{}3 {}1{n} {d}│{n} {y}{}{n} {d}│ 14:07 Sat 05{n}",
        g::BAN,
        g::PENCIL,
        g::BELL,
        g::CHECK,
        g::PENCIL,
        g::BAN,
        g::BELL,
    );
    println!(
        "\n  tabs are the window NUMBER + badges — no branch name; the git segment already names\n  \
         the focused branch. The goal, attention and cron left the bar; the badges\n  \
         went to `workspan tat`'s header."
    );
    println!(
        "\ntofu above? your terminal font isn't a Nerd Font — mirrors: see bn-core/src/glyph.rs"
    );
}

/// Status badge for the tmux status bar. Single source of truth: resolves repo/branch +
/// work-classification through bn-core (no zsh re-implementation). Silent when there's no
/// resolvable note or it's closed, so the bar stays clean on non-repo dirs.
pub(crate) fn emit_tmux_status(cfg: &Config, path: Option<String>) {
    let dir = path
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let Ok(ctx) = resolver::resolve(cfg, &dir) else {
        return;
    };
    let Some(status) = bn_core::rollups::status(cfg, &ctx) else {
        return;
    };
    let todos = status.open_todos;
    let blockers = status.blockers;
    let mut out = String::new();
    if todos > 0 {
        out.push_str(&format!(" \u{f040}{todos}"));
    }
    if blockers > 0 {
        out.push_str(&format!(" \u{f05e}{blockers}"));
    }
    if !out.is_empty() {
        print!("{out}");
    }
}

/// Push the current note's counts into per-window tmux options so `window-status-format`
/// can decorate without spawning workspan each refresh. No-op outside tmux (`$TMUX` unset — e.g.
/// native Windows). Counts are stored EMPTY when zero so tmux `#{?@bn_*,…}` conditionals
/// (which test emptiness, where "0" would read as truthy) stay quiet on a clean note.
pub(crate) fn sync_tmux(cfg: &Config, ctx: &Resolved) {
    if std::env::var_os("TMUX").is_none() {
        return;
    }
    // This decorates the window the process is running in, but `ctx` can be any note — `workspan done
    // --repo x --branch y` resolves elsewhere and would otherwise stamp *this* window with that
    // note's counts. Once the window carries its own identity (see `workspan tmux-reconcile`), we can
    // tell the two apart and decline; a window with no identity yet behaves exactly as before.
    let (win_repo, win_branch) = (
        read_tmux_window_option("@bn_repo"),
        read_tmux_window_option("@bn_branch"),
    );
    if !win_repo.is_empty()
        && !win_branch.is_empty()
        && (win_repo != ctx.repo || win_branch != ctx.branch)
    {
        return;
    }
    let (todos, blockers) = bn_core::rollups::status(cfg, ctx)
        .map(|entry| (entry.open_todos, entry.blockers)).unwrap_or_default();
    set_tmux_window_option("@bn_todos", &badge_count(todos));
    set_tmux_window_option("@bn_blockers", &badge_count(blockers));
}

/// A count as tmux stores it: EMPTY when zero, so `#{?@bn_todos,…}` (which tests emptiness, and
/// would read a literal "0" as truthy) stays quiet on a clean note.
pub(crate) fn badge_count(n: usize) -> String {
    if n == 0 {
        String::new()
    } else {
        n.to_string()
    }
}

/// Set `@bn_agent` on the calling pane's window so `window-status-format` can show live
/// Claude Code activity (working / waiting / done). Fed by CC hooks; `clear` (and any
/// unrecognized value) blanks it so `#{?@bn_agent,…}` conditionals go quiet. No-op outside
/// tmux. I/O-free — no note read, so the hooks it backs stay fast.
///
/// Also stamps `@bn_agent_since` (unix epoch) with when the window entered this state — but
/// only when the state actually changes, so repeated hook fires (several Notification events
/// while waiting) don't reset how long it's been waiting. The jump-picker reads it to show
/// "waiting 4m" and to rank the longest-waiting agent first.
pub(crate) fn set_tmux_agent(state: &str) {
    if std::env::var_os("TMUX").is_none() {
        return;
    }
    let value = normalize_agent_state(state);
    let changed = read_tmux_window_option("@bn_agent") != value;
    set_tmux_window_option("@bn_agent", value);
    if changed {
        let since = if value.is_empty() {
            String::new()
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default()
        };
        set_tmux_window_option("@bn_agent_since", &since);
        // The same pair on the pane, for the split-window border: a window holding two agents
        // has one tab badge but two borders, and each border should speak for its own pane.
        set_tmux_pane_option("@bn_pane_agent", value);
        set_tmux_pane_option("@bn_pane_agent_since", &since);
        if is_alert_state(value) {
            toast_if_unseen(value);
        }
    }
}

/// The states that want a human. `working` and `done` are not alerts: the tab badge carries them.
fn is_alert_state(state: &str) -> bool {
    matches!(state, "waiting" | "needs-decision" | "blocked" | "failed" | "limited")
}

/// The toast text for an agent that just turned `state` in window `label`.
fn toast_text(state: &str, label: &str) -> String {
    let mark = match state {
        "blocked" | "failed" => "✗",
        _ => "●",
    };
    format!("{mark} {label}: agent {state} · prefix Tab to jump")
}

/// Flash a short message on every attached client's status line when an agent turns to an alert
/// state in a window nobody is looking at. If the window is on screen the badge change is already
/// in view, so a toast would only repeat it. `set -g @bn_toast off` turns toasts off.
fn toast_if_unseen(state: &str) {
    let Some(pane) = std::env::var_os("TMUX_PANE").and_then(|p| p.into_string().ok()) else {
        return;
    };
    let show = |fmt: &str| {
        crate::proc::tmux_raw(&["display-message", "-p", "-t", pane.as_str(), fmt])
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    if show("#{@bn_toast}") == "off" || show("#{&&:#{window_active},#{session_attached}}") == "1" {
        return;
    }
    // Focus mode (prefix Z) holds the toast back and counts it for the end-of-focus summary.
    if crate::cmd::tmux_focus::is_focused() {
        crate::cmd::tmux_focus::note_missed();
        return;
    }
    let label = show(
        "#{session_name}:#{window_index} #{?@window_label,#{@window_label},#{?@bn_branch,#{@bn_branch},#{window_name}}}",
    );
    let text = toast_text(state, &label);
    let clients = crate::proc::tmux_raw(&["list-clients", "-F", "#{client_name}"]).unwrap_or_default();
    for client in clients.lines().filter(|c| !c.is_empty()) {
        // -l prints the text literally, so a window name holding `#{…}` is not expanded.
        let _ = crate::proc::tmux_command(&["display-message", "-l", "-d", "4000", "-c", client])
            .arg(&text)
            .status();
    }
    if pops_jump_picker(state) && show("#{@bn_jump_popup}") != "off" {
        popup_jump_picker();
    }
}

/// The states that stop an agent on a human, which open the jump picker (`prefix j`) by
/// themselves. `limited` is an alert but resumes on its own, and the picker leaves it out anyway.
fn pops_jump_picker(state: &str) -> bool {
    is_alert_state(state) && state != "limited"
}

/// The client most recently used, out of `list-clients -F '#{client_activity}\t#{client_name}'`.
fn most_recent_client(rows: &str) -> Option<&str> {
    rows.lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, name)| !name.is_empty())
        .max_by_key(|(act, _)| act.parse::<i64>().unwrap_or(0))
        .map(|(_, name)| name)
}

/// Open the jump picker on the client you used last, so a stopped agent is in front of you
/// without a key press. `run-shell -b` returns at once: a bare `display-popup -E` would hold this
/// hook until the popup closed. tmux opens no second popup over one already showing.
/// `set -g @bn_jump_popup off` turns it off; focus mode (prefix Z) holds it back with the toast.
fn popup_jump_picker() {
    let rows = crate::proc::tmux_raw(&["list-clients", "-F", "#{client_activity}\t#{client_name}"])
        .unwrap_or_default();
    let Some(client) = most_recent_client(&rows) else {
        return;
    };
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_else(|| "workspan".to_string());
    let popup = format!(
        "tmux display-popup -E -w 80% -h 70% -c '{client}' \"exec '{exe}' jump\""
    );
    let _ = crate::proc::tmux_command(&["run-shell", "-b"]).arg(&popup).status();
}


/// `tmux set-option -p -t $TMUX_PANE <name> <value>` — a pane-scoped user option on the calling
/// pane. Best-effort, like the window variant.
fn set_tmux_pane_option(name: &str, value: &str) {
    let Some(pane) = std::env::var_os("TMUX_PANE") else {
        return;
    };
    let _ = crate::proc::tmux_command(&["set-option", "-p", "-t"])
        .arg(pane)
        .arg(name)
        .arg(value)
        .status();
}

/// The `@bn_agent` vocabulary, and the single place that decides what is a legal value.
///
/// `working`/`waiting`/`done` are what the harness hooks fire. The rest are escalation states the
/// fleet classifier produces and, until now, could not store: `blocked` and `needs-decision` mean
/// an agent is stopped on a human, `limited` means it hit a usage cap, and `failed` means it died.
/// `failed` in particular was being rejected here while `workspan agent done --failed` passed it, so a
/// crashed agent's badge was silently *cleared* — its window then looked identical to an idle one.
/// Anything unrecognized still blanks the badge, which is how callers clear it.
pub(crate) fn normalize_agent_state(state: &str) -> &str {
    match state {
        "working" | "waiting" | "done" | "blocked" | "needs-decision" | "limited" | "failed" => {
            state
        }
        _ => "", // clear / unknown
    }
}

/// `tmux set-option -w [-t <target>] <name> <value>` — sets a window-scoped user option.
/// `target` names the window; `None` falls back to the calling pane's window (`$TMUX_PANE`),
/// which is what the hook-driven callers want. Best-effort; failures are ignored.
pub(crate) fn set_tmux_window_option_on(target: Option<&str>, name: &str, value: &str) {
    let mut cmd = crate::proc::tmux_command(&["set-option", "-w"]);
    match target {
        Some(t) => {
            cmd.arg("-t").arg(t);
        }
        None => {
            if let Some(pane) = std::env::var_os("TMUX_PANE") {
                cmd.arg("-t").arg(pane);
            }
        }
    }
    cmd.arg(name).arg(value);
    let _ = cmd.status();
}

/// Set a window-scoped user option on the calling pane's window.
pub(crate) fn set_tmux_window_option(name: &str, value: &str) {
    set_tmux_window_option_on(None, name, value);
}

/// Read a window-scoped user option for the calling pane's window (`$TMUX_PANE`); empty
/// string if unset or tmux errors. `-q` stays quiet on a missing option, `-v` prints the
/// bare value.
pub(crate) fn read_tmux_window_option(name: &str) -> String {
    let mut cmd = crate::proc::tmux_command(&["show-options", "-wqv"]);
    if let Some(pane) = std::env::var_os("TMUX_PANE") {
        cmd.arg("-t").arg(pane);
    }
    cmd.arg(name);
    match cmd.output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod toast_tests {
    use super::*;

    #[test]
    fn only_states_that_want_a_human_raise_a_toast() {
        for s in ["waiting", "needs-decision", "blocked", "failed", "limited"] {
            assert!(is_alert_state(s), "{s}");
        }
        for s in ["working", "done", ""] {
            assert!(!is_alert_state(s), "{s}");
        }
    }

    #[test]
    fn the_toast_names_the_window_and_how_to_get_there() {
        assert_eq!(
            toast_text("waiting", "work:3 feat-x"),
            "● work:3 feat-x: agent waiting · prefix Tab to jump"
        );
        assert!(toast_text("failed", "w:1 x").starts_with('✗'));
    }

    #[test]
    fn a_stopped_agent_opens_the_jump_picker_but_a_rate_limit_does_not() {
        for s in ["waiting", "needs-decision", "blocked", "failed"] {
            assert!(pops_jump_picker(s), "{s}");
        }
        for s in ["limited", "working", "done", ""] {
            assert!(!pops_jump_picker(s), "{s}");
        }
    }

    #[test]
    fn the_picker_goes_to_the_client_used_last() {
        let rows = "100\t/dev/pts/1\n300\t/dev/pts/4\n200\t/dev/pts/2\n";
        assert_eq!(most_recent_client(rows), Some("/dev/pts/4"));
        assert_eq!(most_recent_client(""), None);
    }
}
