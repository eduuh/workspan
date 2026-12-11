//! What a finished pane should look like on the tab bar.
//!
//! Completion used to reach the badge one way only: `monitor-silence` fired `alert-silence` after
//! 12s of quiet, and the window got a green ✓. Silence is a *proxy* — it cannot tell a job that
//! finished from an agent that is thinking, and it gives a failed build the same tick as a clean
//! one. tmux knows better: a pane that exits carries its status in `#{pane_dead_status}`.
//!
//! Measured on tmux 3.7b, the two hooks that report this are mutually exclusive, so both can be
//! bound without double-badging a window:
//!
//! | `remain-on-exit` | hook that fires | `#{pane_dead_status}` |
//! |---|---|---|
//! | `on`  | `pane-died`   | available |
//! | `off` | `pane-exited` | empty (the pane is already gone) |
//!
//! tmux 3.8 adds a third source that needs no exit at all: a shell that emits OSC 133 `D;<status>`
//! fires `pane-command-finished` each time a command returns to the prompt, with the command's own
//! exit status. That is the real answer to "did the thing I was watching finish, and did it work"
//! for a pane that stays alive — the case the silence watch could only guess at.
//!
//! The decisions ([`done_mark`], [`should_badge`]) are pure, so they are testable without a tmux
//! server; [`emit`] is the thin tmux I/O around them.

/// How a finished window should be marked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DoneMark {
    /// Stored in `@bn_done`; `window-status-format` renders it and colours by value.
    pub glyph: &'static str,
    /// The line for the desktop toast.
    pub message: String,
    /// Whether this was a failure, for the toast's urgency.
    pub failed: bool,
}

/// The glyph a clean finish gets — unchanged from the silence-watch behaviour.
pub(crate) const OK_GLYPH: &str = "\u{2713}"; // ✓
/// The glyph a non-zero exit gets. `window-status-format` matches on this exact value to pick red.
pub(crate) const FAIL_GLYPH: &str = "\u{2717}"; // ✗

/// Decide the badge from whatever tmux reported as the pane's exit status.
///
/// `None`, empty, or unparseable all mean the same thing: the pane finished but its status is not
/// knowable — `remain-on-exit` was off so the pane was gone before we looked, or the silence watch
/// fired rather than an exit. That is not a failure, and guessing one would cry wolf on every
/// ordinary shell exit, so it keeps the neutral ✓.
pub(crate) fn done_mark(name: &str, status: Option<&str>) -> DoneMark {
    match status.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => match s.parse::<i32>() {
            Ok(0) => ok(name),
            Ok(code) => DoneMark {
                glyph: FAIL_GLYPH,
                message: format!("{name} failed (exit {code})"),
                failed: true,
            },
            // tmux can report a signal death as text rather than a number; say what happened
            // instead of pretending it was clean.
            Err(_) => DoneMark {
                glyph: FAIL_GLYPH,
                message: format!("{name} failed ({s})"),
                failed: true,
            },
        },
        None => ok(name),
    }
}

/// What asked for the badge. Each arrives from a different tmux hook, and they do not know the same
/// things: only `Died` still has the pane, so only `Died` has an exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// `alert-silence`: a watched window went quiet. The original, proxy signal.
    Silence,
    /// `pane-died`: the pane exited and `remain-on-exit` kept it, so its status is known.
    Died,
    /// `pane-exited`: the pane exited and is already gone, so its status is not.
    Exited,
    /// `pane-command-finished` (tmux 3.8, OSC 133): a command returned to the shell prompt. The
    /// pane lives on and the command's status is known.
    Command,
}

impl Trigger {
    /// Which hook this invocation came from, read off the flags the hook passed.
    pub(crate) fn from_flags(status: Option<&str>, exited: bool, command: bool) -> Trigger {
        match (status, exited, command) {
            (_, _, true) => Trigger::Command,
            (Some(_), _, _) => Trigger::Died,
            (None, true, _) => Trigger::Exited,
            (None, false, _) => Trigger::Silence,
        }
    }
}

/// Whether a trigger should badge the window at all.
///
/// `pane-died` only happens where `remain-on-exit` kept the pane, which workspan sets on the windows it
/// runs work in (agent windows, failed picker jobs), so a window that is still there always gets
/// its outcome. `pane-exited` fires for every pane that closes, including a shell someone typed
/// `exit` into, so it badges only a window that is still there and is being watched. The silence
/// watch badges as it always has. `pane-command-finished` fires after every command in every shell,
/// so like `pane-exited` it badges only a window someone asked to watch.
pub(crate) fn should_badge(trigger: Trigger, window_exists: bool, monitor_silence: &str) -> bool {
    match trigger {
        Trigger::Silence => true,
        Trigger::Died => window_exists,
        Trigger::Exited | Trigger::Command => {
            window_exists && !matches!(monitor_silence.trim(), "" | "0")
        }
    }
}

/// `workspan tmux-done-badge <window> [--status=<s>] [--exited | --command]`: mark a finished window.
///
/// Every step is best-effort, because this runs inside a tmux hook, and a hook that fails is worse
/// than a badge that is missing.
pub(crate) fn emit(win: &str, status: Option<&str>, exited: bool, command: bool) {
    if win.is_empty() {
        return;
    }
    let trigger = Trigger::from_flags(status, exited, command);
    // One read for whether the window is still there, its name, and whether it is watched. A
    // window that is gone answers nothing, which is how `pane-exited` on a last pane stays quiet.
    let facts = crate::proc::tmux_raw(&[
        "display-message",
        "-p",
        "-t",
        win,
        "#{window_id}\t#{window_name}\t#{monitor-silence}",
    ])
    .unwrap_or_default();
    let fields: Vec<&str> = facts.trim_end().split('\t').collect();
    let id = fields.first().copied().unwrap_or("");
    let exists = !id.is_empty() && (!win.starts_with('@') || id == win);
    if !should_badge(trigger, exists, fields.get(2).copied().unwrap_or("")) {
        return;
    }
    let name = fields.get(1).copied().filter(|n| !n.is_empty()).unwrap_or("window");
    let mark = done_mark(name, status);
    let _ = crate::proc::tmux_run(&["set-window-option", "-t", win, "@bn_done", mark.glyph]);
    let _ = crate::proc::tmux_run(&["set-window-option", "-t", win, "monitor-silence", "0"]);
    // A clean finish is a completion, which the default bar shows as the badge alone. A failure
    // means work stopped, which is worth an interruption.
    let (class, key) = match (mark.failed, trigger) {
        (true, _) => (crate::toast::Class::Blocking, format!("tmux:{win}:failed")),
        (false, Trigger::Silence) => (crate::toast::Class::Completion, format!("tmux:{win}:silent")),
        (false, _) => (crate::toast::Class::Completion, format!("tmux:{win}:exit")),
    };
    let _ = crate::toast::toast(class, &key, "tmux", "tmux", &mark.message);
}

fn ok(name: &str) -> DoneMark {
    DoneMark {
        glyph: OK_GLYPH,
        message: format!("{name} finished"),
        failed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_mark_reads_the_exit_status() {
        for (label, name, status, glyph, message, failed) in [
            ("clean exit", "build", Some("0"), OK_GLYPH, "build finished", false),
            ("non-zero exit", "build", Some("3"), FAIL_GLYPH, "build failed (exit 3)", true),
            // `pane-exited` (remain-on-exit off) and the silence watch both land here. Treating an
            // unknown status as failure would flag every ordinary shell exit.
            ("absent status", "agent", None, OK_GLYPH, "agent finished", false),
            ("empty status", "agent", Some(""), OK_GLYPH, "agent finished", false),
            ("blank status", "agent", Some("   "), OK_GLYPH, "agent finished", false),
            ("non-numeric status", "build", Some("killed"), FAIL_GLYPH, "build failed (killed)", true),
        ] {
            let m = done_mark(name, status);
            assert_eq!(m.glyph, glyph, "{label}");
            assert_eq!(m.message, message, "{label}");
            assert_eq!(m.failed, failed, "{label}");
        }
    }

    #[test]
    fn each_hook_is_recognised_from_its_flags() {
        assert_eq!(Trigger::from_flags(None, false, false), Trigger::Silence);
        assert_eq!(Trigger::from_flags(Some("1"), false, false), Trigger::Died);
        assert_eq!(Trigger::from_flags(Some(""), false, false), Trigger::Died);
        assert_eq!(Trigger::from_flags(None, true, false), Trigger::Exited);
        // `pane-command-finished` passes a status too; the flag is what tells it from `pane-died`.
        assert_eq!(Trigger::from_flags(Some("1"), false, true), Trigger::Command);
        assert_eq!(Trigger::from_flags(None, false, true), Trigger::Command);
    }

    #[test]
    fn should_badge_per_trigger() {
        for (label, trigger, exists, monitor, expected) in [
            ("command, watched", Trigger::Command, true, "12", true),
            // every `ls` would badge its tab
            ("command, unwatched", Trigger::Command, true, "0", false),
            ("command, window gone", Trigger::Command, false, "12", false),
            ("died, unwatched", Trigger::Died, true, "0", true),
            ("died, no monitor", Trigger::Died, true, "", true),
            ("died, window gone", Trigger::Died, false, "12", false),
            ("exited, watched", Trigger::Exited, true, "12", true),
            // a plain shell someone closed
            ("exited, unwatched", Trigger::Exited, true, "0", false),
            ("exited, no monitor", Trigger::Exited, true, "", false),
            // the last pane took the window with it
            ("exited, window gone", Trigger::Exited, false, "12", false),
            ("silence", Trigger::Silence, true, "0", true),
        ] {
            assert_eq!(should_badge(trigger, exists, monitor), expected, "{label}");
        }
    }
}
