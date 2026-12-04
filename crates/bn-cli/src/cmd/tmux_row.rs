//! `workspan tmux-row` — the optional second status row (`prefix b` toggles it).
//!
//! One line of tmux markup: every window whose agent wants a human, by name and time in state,
//! then how many agents are working, then today's goal progress. It is the cockpit popup
//! (`prefix S`) flattened onto the bar for when you want it in view, and it is off by default so
//! the one-row bar stays lean (#1349).
//!
//! Read-only and cheap: one `list-windows -a` and one day-file read. It never rolls the day over;
//! goals carried forward appear once `workspan daily` has run.
use crate::*;

const RED: &str = "#f7768e";
const AMBER: &str = "#e0af68";
const BLUE: &str = "#7aa2f7";
const DIM: &str = "#565f89";

/// Time in state, `Ns` / `Nm` / `Nh`, or empty when `since` is not an epoch.
fn dur(since: &str, now: i64) -> String {
    let Ok(s) = since.parse::<i64>() else {
        return String::new();
    };
    match (now - s).max(0) {
        d if d < 60 => format!("{d}s"),
        d if d < 3600 => format!("{}m", d / 60),
        d => format!("{}h", d / 3600),
    }
}

/// The agent part of the row from `list-windows -a` rows of
/// `window_id\tsession\tindex\tlabel\t@bn_agent\t@bn_agent_since`: one item per window wanting a
/// human, then a working count. Empty when no agent is in any of those states.
///
/// Each item is a `range=user|j<window_id>` click target: tmux.conf's `MouseDown1Status` switches to
/// that window (across sessions) and `MouseDown3Status` opens the peek-and-reply popup on it.
pub(crate) fn agents_segment(lines: &str, now: i64) -> String {
    let mut items: Vec<String> = Vec::new();
    let mut working = 0usize;
    for line in lines.lines() {
        let f: Vec<&str> = line.splitn(6, '\t').collect();
        let [id, session, index, label, agent, since] = f[..] else {
            continue;
        };
        let (colour, tag) = match agent {
            "waiting" => (AMBER, "needs you"),
            "needs-decision" => (AMBER, "decide"),
            "limited" => (AMBER, "limited"),
            "blocked" => (RED, "blocked"),
            "failed" => (RED, "failed"),
            "working" => {
                working += 1;
                continue;
            }
            _ => continue,
        };
        // A label holding `#` would be read as markup; tmux's escape for a literal `#` is `##`.
        let label = label.replace('#', "##");
        let t = dur(since, now);
        let t = if t.is_empty() { t } else { format!(" #[fg={DIM}]{t}") };
        items.push(format!(
            "#[range=user|j{id}]#[fg={colour}]● {tag} #[default]{session}:{index} {label}{t}#[norange]"
        ));
    }
    if working > 0 {
        items.push(format!("#[fg={BLUE}]● {working} working"));
    }
    items.join(&format!("#[fg={DIM}]  ·  "))
}

/// `goals 2/5` — done over total — or empty when the day has no goals.
pub(crate) fn goals_segment(daily: &bn_core::daily::Daily) -> String {
    let total = daily.front.goals.len();
    if total == 0 {
        return String::new();
    }
    let done = daily.completed().count();
    format!("#[fg={DIM}]goals #[default]{done}/{total}")
}

pub(crate) fn emit_tmux_row(cfg: &Config) {
    // Focus mode: the row is the one place that would keep listing what wants you, so it steps aside.
    if crate::cmd::tmux_focus::is_focused() {
        let left = crate::cmd::tmux_focus::minutes_left();
        print!("#[fg={DIM}]◐ focus · {left}m left · prefix Z to end");
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let fmt = "#{window_id}\t#{session_name}\t#{window_index}\t#{?@window_label,#{@window_label},#{?@bn_branch,#{@bn_branch},#{window_name}}}\t#{@bn_agent}\t#{@bn_agent_since}";
    let windows = crate::proc::tmux_raw(&["list-windows", "-a", "-F", fmt]).unwrap_or_default();
    let mut parts = vec![agents_segment(&windows, now)];
    if let Ok(day) = bn_core::daily::read(&cfg.daily_file(&today())) {
        parts.push(goals_segment(&day));
    }
    parts.retain(|p| !p.is_empty());
    if parts.is_empty() {
        print!("#[fg={DIM}]all quiet");
    } else {
        print!("{}", parts.join(&format!("#[fg={DIM}]   │   ")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_wanting_a_human_are_named_and_working_ones_counted() {
        let rows = "@3\twork\t3\tfeat-x\twaiting\t880\n\
                    @4\twork\t4\tfix-y\tworking\t900\n\
                    @9\tops\t1\tdeploy\tblocked\t\n\
                    @5\twork\t5\tshell\t\t\n";
        let s = agents_segment(rows, 1000);
        assert!(s.contains("needs you #[default]work:3 feat-x #[fg=#565f89]2m"), "{s}");
        assert!(s.contains("blocked #[default]ops:1 deploy"), "{s}");
        assert!(s.ends_with("● 1 working"), "{s}");
        assert!(!s.contains("shell"), "{s}");
        assert!(s.starts_with("#[range=user|j@3]"), "{s}");
        assert!(s.contains("#[range=user|j@9]"), "{s}");
    }

    #[test]
    fn a_quiet_server_has_no_agent_segment() {
        assert_eq!(agents_segment("@1\twork\t1\tsh\t\t\n", 0), "");
    }

    #[test]
    fn a_hash_in_a_label_is_escaped() {
        assert!(agents_segment("@1\tw\t1\tpr#42\twaiting\t\n", 0).contains("pr##42"));
    }

    #[test]
    fn durations_step_from_seconds_to_hours() {
        assert_eq!(dur("990", 1000), "10s");
        assert_eq!(dur("400", 1000), "10m");
        assert_eq!(dur("0", 7200), "2h");
        assert_eq!(dur("", 1000), "");
    }
}
