//! `workspan tmux-row` — the optional second status row (`prefix b` toggles it).
//!
//! One line of tmux markup: every window whose agent wants a human, by name and time in state,
//! then how many agents are working, then other mesh machines' agents that want you, then today's
//! goal progress. It is the cockpit popup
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
        if agent == "working" {
            working += 1;
            continue;
        }
        let Some((colour, tag)) = alert_tag(agent) else {
            continue;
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

/// The tag and colour for an agent state that wants a human; `None` for any other state.
fn alert_tag(state: &str) -> Option<(&'static str, &'static str)> {
    match state {
        "waiting" => Some((AMBER, "needs you")),
        "needs-decision" => Some((AMBER, "decide")),
        "limited" => Some((AMBER, "limited")),
        "blocked" => Some((RED, "blocked")),
        "failed" => Some((RED, "failed")),
        _ => None,
    }
}

/// The cache lines for other machines' agents that want you: `host\ttarget\tstate`, from what
/// `workspan agent live --mesh` collected. Machines that did not answer add nothing.
pub(crate) fn mesh_lines(mesh: &[(String, Option<Vec<serde_json::Value>>)]) -> String {
    let mut out = String::new();
    for (host, agents) in mesh {
        for a in agents.iter().flatten() {
            let state = a["state"].as_str().unwrap_or("");
            if alert_tag(state).is_some() {
                // `target` is another machine's report: a tab or newline in it would forge a cache
                // line (and with it a host), so control characters never reach the file.
                let target = no_controls(a["target"].as_str().unwrap_or("?"));
                out.push_str(&format!("{}\t{target}\t{state}\n", no_controls(host)));
            }
        }
    }
    out
}

fn no_controls(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// A host that may become a click target. The range name is pasted into a shell command
/// (`workspan connect '<host>'`), so only ssh-alias characters pass, and it must fit tmux's
/// 15-byte range name with the `h` prefix.
pub(crate) fn clickable_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 14
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The mesh part of the row from [`mesh_lines`]. An item is a `range=user|h<host>` click target
/// (`workspan connect <host>`) when [`clickable_host`] allows it.
pub(crate) fn mesh_segment(lines: &str) -> String {
    let items: Vec<String> = lines
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(3, '\t').collect();
            let [host, target, state] = f[..] else {
                return None;
            };
            let (colour, tag) = alert_tag(state)?;
            let target = target.replace('#', "##");
            let shown = host.replace('#', "##");
            let body = format!("#[fg={colour}]● {tag} #[fg={DIM}]{shown}·#[default]{target}");
            Some(if clickable_host(host) {
                format!("#[range=user|h{host}]{body}#[norange]")
            } else {
                body
            })
        })
        .collect();
    items.join(&format!("#[fg={DIM}]  ·  "))
}

fn mesh_cache() -> std::path::PathBuf {
    bn_core::resolver::state_dir().join("tmux-row-mesh")
}

/// `--refresh-mesh`: ask the mesh (ssh, so slow) and rewrite the cache the row reads.
pub(crate) fn refresh_mesh() {
    let cache = mesh_cache();
    let _ = std::fs::write(&cache, mesh_lines(&crate::agent_live::mesh_agents(false).0));
    let _ = std::fs::remove_file(cache.with_extension("lock"));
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
    // Other machines' agents come from a cache a detached refresh keeps under a minute old, so
    // the row never waits on ssh. A machine with no mesh hosts writes an empty cache once a minute.
    let cache = mesh_cache();
    parts.push(mesh_segment(
        &std::fs::read_to_string(&cache).unwrap_or_default(),
    ));
    crate::cmd::tmux_pr::refresh_if_stale(
        &cache,
        &["tmux-row", "--refresh-mesh"],
        std::path::Path::new("/"),
    );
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
    fn mesh_agents_wanting_you_are_cached_and_tagged_by_host() {
        let mesh = vec![
            (
                "devbox".to_string(),
                Some(vec![
                    serde_json::json!({"target": "api:fix-x", "state": "waiting"}),
                    serde_json::json!({"target": "api:feat-y", "state": "working"}),
                ]),
            ),
            ("down".to_string(), None),
        ];
        let lines = mesh_lines(&mesh);
        assert_eq!(lines, "devbox\tapi:fix-x\twaiting\n");
        let seg = mesh_segment(&lines);
        assert!(seg.starts_with("#[range=user|hdevbox]"), "{seg}");
        assert!(seg.contains("devbox·#[default]api:fix-x"), "{seg}");
    }

    #[test]
    fn a_host_too_long_for_a_range_name_is_shown_but_not_clickable() {
        let seg = mesh_segment("a-very-long-hostname\tr:b\tblocked\n");
        assert!(!seg.contains("range=user"), "{seg}");
        assert!(seg.contains("blocked"), "{seg}");
    }

    #[test]
    fn a_forged_line_in_a_remote_target_cannot_add_a_host() {
        let mesh = vec![(
            "devbox".to_string(),
            Some(vec![serde_json::json!({
                "target": "x\tblocked\nevil';rm -rf ~;'\tr:b",
                "state": "waiting"
            })]),
        )];
        let lines = mesh_lines(&mesh);
        assert_eq!(lines.lines().count(), 1, "{lines:?}");
        assert!(lines.starts_with("devbox\t"), "{lines:?}");
    }

    #[test]
    fn only_plain_alias_hosts_are_clickable() {
        assert!(clickable_host("devbox-2.lan"));
        assert!(!clickable_host("x';rm -rf ~;'"));
        assert!(!clickable_host("a#{b}"));
        assert!(!clickable_host(""));
        let seg = mesh_segment("a'b\tr:b\twaiting\n");
        assert!(!seg.contains("range=user"), "{seg}");
    }

    #[test]
    fn durations_step_from_seconds_to_hours() {
        assert_eq!(dur("990", 1000), "10s");
        assert_eq!(dur("400", 1000), "10m");
        assert_eq!(dur("0", 7200), "2h");
        assert_eq!(dur("", 1000), "");
    }
}
