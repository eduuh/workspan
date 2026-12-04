//! `workspan tmux-focus start <mins> | stop | end --until <epoch>` — focus mode (`prefix Z`).
//!
//! While focus is on, agent toasts are held back (counted in `@bn_focus_missed`), the bar shows a
//! countdown and the second row says focus instead of listing agents. The tab badges stay: they
//! are passive, and hiding them would hide where things stand when you look up.
//!
//! State lives in two global tmux options, so every client and every hook sees the same answer:
//! `@bn_focus_until` (epoch seconds) and `@bn_focus_missed` (toasts held back). `start` schedules
//! its own end with tmux's `run-shell -d`, passing the `until` it set; `end` only acts when that
//! still matches, so restarting or stopping focus makes the old timer a no-op.

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn global(name: &str) -> String {
    crate::proc::tmux_raw(&["show-options", "-gqv", name])
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Whether focus is on at `now`, from the raw `@bn_focus_until` value.
pub(crate) fn focus_active(until: &str, now: i64) -> bool {
    until.parse::<i64>().is_ok_and(|u| u > now)
}

/// Whether focus is on right now. Read by the toast path and the second row.
pub(crate) fn is_focused() -> bool {
    focus_active(&global("@bn_focus_until"), now())
}

/// Minutes left, rounded up, for the second row.
pub(crate) fn minutes_left() -> i64 {
    global("@bn_focus_until")
        .parse::<i64>()
        .map(|u| ((u - now()).max(0) + 59) / 60)
        .unwrap_or(0)
}

/// Count one toast that focus held back.
pub(crate) fn note_missed() {
    let n = global("@bn_focus_missed").parse::<u64>().unwrap_or(0) + 1;
    let _ = crate::proc::tmux_raw(&["set-option", "-g", "@bn_focus_missed", &n.to_string()]);
}

/// The end-of-focus summary from the held-back count and the windows still wanting you.
pub(crate) fn summary_text(missed: u64, waiting: &[String]) -> String {
    let held = match missed {
        0 => "nothing held back".to_string(),
        1 => "1 alert held back".to_string(),
        n => format!("{n} alerts held back"),
    };
    if waiting.is_empty() {
        return format!("Focus over · {held} · nothing needs you now");
    }
    let shown: Vec<&str> = waiting.iter().take(3).map(String::as_str).collect();
    let more = waiting.len().saturating_sub(3);
    let more = if more > 0 { format!(" +{more}") } else { String::new() };
    format!(
        "Focus over · {held} · needs you: {}{more} · prefix Tab",
        shown.join(", ")
    )
}

/// `session:index name` of every window whose agent wants a human, from
/// `session\tindex\tlabel\t@bn_agent` rows.
pub(crate) fn waiting_windows(rows: &str) -> Vec<String> {
    rows.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(4, '\t').collect();
            let [s, i, label, agent] = f[..] else {
                return None;
            };
            matches!(
                agent,
                "waiting" | "needs-decision" | "blocked" | "failed" | "limited"
            )
            .then(|| format!("{s}:{i} {label}"))
        })
        .collect()
}

fn toast_all(text: &str, ms: &str) {
    let clients =
        crate::proc::tmux_raw(&["list-clients", "-F", "#{client_name}"]).unwrap_or_default();
    for c in clients.lines().filter(|c| !c.is_empty()) {
        let _ = crate::proc::tmux_raw(&["display-message", "-l", "-d", ms, "-c", c, text]);
    }
}

fn start(mins: u64) {
    let until = now() + (mins as i64) * 60;
    let until_s = until.to_string();
    let _ = crate::proc::tmux_raw(&["set-option", "-g", "@bn_focus_until", &until_s]);
    let _ = crate::proc::tmux_raw(&["set-option", "-g", "@bn_focus_missed", "0"]);
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "workspan".into());
    let cmd = format!("'{exe}' tmux-focus end --until {until}");
    let _ = crate::proc::tmux_raw(&["run-shell", "-b", "-d", &(mins * 60).to_string(), &cmd]);
    let _ = crate::proc::tmux_raw(&["refresh-client", "-S"]);
    toast_all(&format!("Focus on for {mins}m · toasts held back"), "2500");
}

fn finish() {
    let missed = global("@bn_focus_missed").parse::<u64>().unwrap_or(0);
    let _ = crate::proc::tmux_raw(&["set-option", "-gu", "@bn_focus_until"]);
    let _ = crate::proc::tmux_raw(&["set-option", "-gu", "@bn_focus_missed"]);
    let rows = crate::proc::tmux_raw(&[
        "list-windows",
        "-a",
        "-F",
        "#{session_name}\t#{window_index}\t#{?@window_label,#{@window_label},#{?@bn_branch,#{@bn_branch},#{window_name}}}\t#{@bn_agent}",
    ])
    .unwrap_or_default();
    let _ = crate::proc::tmux_raw(&["refresh-client", "-S"]);
    toast_all(&summary_text(missed, &waiting_windows(&rows)), "8000");
}

pub(crate) fn emit_tmux_focus(action: &str, mins: Option<u64>, until: Option<i64>) {
    match action {
        "start" => start(mins.unwrap_or(25).clamp(1, 240)),
        // Also clears a focus whose scheduled end was lost (tmux restarted mid-focus).
        "stop" => {
            if !global("@bn_focus_until").is_empty() {
                finish();
            }
        }
        // The scheduled end: only when the focus it was scheduled for is still the current one.
        "end" => {
            if until.is_some_and(|u| global("@bn_focus_until") == u.to_string()) {
                finish();
            }
        }
        other => eprintln!("tmux-focus: unknown action {other:?} (start | stop | end)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_is_on_only_before_its_end() {
        assert!(focus_active("1000", 999));
        assert!(!focus_active("1000", 1000));
        assert!(!focus_active("", 0));
        assert!(!focus_active("soon", 0));
    }

    #[test]
    fn the_summary_says_what_was_held_back_and_what_waits() {
        assert_eq!(
            summary_text(0, &[]),
            "Focus over · nothing held back · nothing needs you now"
        );
        let w: Vec<String> = ["a:1 x", "a:2 y", "b:1 z", "b:2 w"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            summary_text(3, &w),
            "Focus over · 3 alerts held back · needs you: a:1 x, a:2 y, b:1 z +1 · prefix Tab"
        );
        assert!(summary_text(1, &w[..1]).contains("1 alert held back"));
    }

    #[test]
    fn only_windows_wanting_a_human_are_listed() {
        let rows = "a\t1\tx\twaiting\na\t2\ty\tworking\nb\t1\tz\tfailed\nb\t2\tw\t\n";
        assert_eq!(waiting_windows(rows), vec!["a:1 x", "b:1 z"]);
    }
}
