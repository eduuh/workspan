//! Escalate ignored waits to your phone (ntfy) when you are away from tmux.
//!
//! Runs inside `workspan watch`'s 2-minute pass, which stays the one owner of attention delivery:
//! the desktop toast for a new wait is still `watch`'s. This only adds the case the desktop toast
//! cannot reach — an agent that has wanted you for [`IGNORED_SECS`] while no tmux client has had a
//! keypress for as long. Nothing is sent unless `[notify] ntfy_topic` is set.
//!
//! Each wait is pushed once: the window's `@bn_escalated` records the `@bn_agent_since` it was
//! pushed for, so a new wait in the same window (a new `since`) can push again.
use crate::*;

/// How long a wait, and your absence, must last before it reaches the phone.
const IGNORED_SECS: i64 = 600;

/// One window whose wait is due for a push.
#[derive(Debug, PartialEq)]
pub(crate) struct Due {
    window_id: String,
    since: String,
    label: String,
    state: String,
}

/// Whether every client has been idle for [`IGNORED_SECS`] (or none is attached), from
/// `list-clients -F '#{client_activity}'` rows.
pub(crate) fn away(activity_rows: &str, now: i64) -> bool {
    away_for(activity_rows, now, IGNORED_SECS)
}

/// [`away`] with the absence threshold as a parameter: every client idle for `secs`, or none.
pub(crate) fn away_for(activity_rows: &str, now: i64, secs: i64) -> bool {
    activity_rows
        .lines()
        .filter_map(|l| l.trim().parse::<i64>().ok())
        .all(|t| now - t >= secs)
}

/// Windows due a push from `window_id\tsession\tindex\tlabel\t@bn_agent\t@bn_agent_since\t@bn_escalated`.
pub(crate) fn due(rows: &str, now: i64) -> Vec<Due> {
    rows.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(7, '\t').collect();
            let [id, sess, idx, label, state, since, done] = f[..] else {
                return None;
            };
            let wants = matches!(
                state,
                "waiting" | "needs-decision" | "blocked" | "failed" | "limited"
            );
            let t = since.parse::<i64>().ok()?;
            (wants && now - t >= IGNORED_SECS && done != since).then(|| Due {
                window_id: id.to_string(),
                since: since.to_string(),
                label: format!("{sess}:{idx} {label}"),
                state: state.to_string(),
            })
        })
        .collect()
}

/// The push's title and body: one batched message, not one per window.
pub(crate) fn message(due: &[Due], now: i64) -> (String, String) {
    let title = match due.len() {
        1 => "1 agent needs you".to_string(),
        n => format!("{n} agents need you"),
    };
    let body = due
        .iter()
        .map(|d| {
            let mins = d
                .since
                .parse::<i64>()
                .map(|s| (now - s) / 60)
                .unwrap_or(0);
            format!("{} · {} {mins}m", d.label, d.state)
        })
        .collect::<Vec<_>>()
        .join("\n");
    (title, body)
}

/// The access token for a server that denies anonymous publishing: the first line of
/// `~/.config/bn/ntfy-token`, machine-local and outside the synced config. Accepts a bare `tk_…`
/// or ntfy's `user:tk_…[:label]` provisioning form. `None` when the file is absent or empty.
pub(crate) fn token_from(raw: &str) -> Option<String> {
    let line = raw.lines().next()?.trim();
    let tok = line
        .split([':', ',', ';'])
        .map(str::trim)
        .find(|p| p.starts_with("tk_"))
        .unwrap_or(line);
    (!tok.is_empty()).then(|| tok.to_string())
}

/// Whether a token file is present and readable, for `workspan notify status`.
pub(crate) fn has_token() -> bool {
    token().is_some()
}

fn token() -> Option<String> {
    let path = bn_core::resolver::config_dir().join("ntfy-token");
    token_from(&std::fs::read_to_string(path).ok()?)
}

fn post(ntfy: &bn_core::notify::policy::Ntfy, title: &str, body: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut req = agent
        .post(&format!("{}/{}", ntfy.server, ntfy.topic))
        .header("Title", title)
        .header("Priority", "high")
        .header("Tags", "bell");
    if let Some(tok) = token() {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    req.send(body).is_ok_and(|r| r.status().is_success())
}

/// One escalation pass. Silent and best-effort: a failed push is retried on the next pass because
/// nothing is marked until the server accepts it.
pub(crate) fn run(cfg: &Config) {
    let Some(ntfy) = cfg.notify.ntfy.as_ref().filter(|_| cfg.notify.enabled) else {
        return;
    };
    let now = bn_core::util::now_epoch_secs();
    let clients =
        crate::proc::tmux_raw(&["list-clients", "-F", "#{client_activity}"]).unwrap_or_default();
    if !away(&clients, now) {
        return;
    }
    let rows = crate::proc::tmux_raw(&[
        "list-windows",
        "-a",
        "-F",
        "#{window_id}\t#{session_name}\t#{window_index}\t#{?@window_label,#{@window_label},#{?@bn_branch,#{@bn_branch},#{window_name}}}\t#{@bn_agent}\t#{@bn_agent_since}\t#{@bn_escalated}",
    ])
    .unwrap_or_default();
    let due = due(&rows, now);
    if due.is_empty() {
        return;
    }
    let (title, body) = message(&due, now);
    if post(ntfy, &title, &body) {
        for d in &due {
            let _ = crate::proc::tmux_raw(&[
                "set-option",
                "-w",
                "-t",
                &d.window_id,
                "@bn_escalated",
                &d.since,
            ]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn away_means_every_client_idle_or_none_attached() {
        assert!(away("", 1000));
        assert!(away("100\n200\n", 1000));
        assert!(!away("100\n900\n", 1000));
    }

    #[test]
    fn only_long_unpushed_waits_are_due() {
        let rows = "@1\tw\t1\tfix\twaiting\t100\t\n\
                    @2\tw\t2\tnew\twaiting\t900\t\n\
                    @3\tw\t3\tsent\tblocked\t100\t100\n\
                    @4\tw\t4\tbusy\tworking\t100\t\n\
                    @5\tw\t5\tagain\tfailed\t200\t100\n";
        let d = due(rows, 1000);
        let ids: Vec<&str> = d.iter().map(|x| x.window_id.as_str()).collect();
        assert_eq!(ids, vec!["@1", "@5"]);
    }

    #[test]
    fn a_token_is_read_bare_or_from_the_provisioning_form() {
        assert_eq!(token_from("tk_abc\n").as_deref(), Some("tk_abc"));
        assert_eq!(token_from("n8n:tk_abc:label").as_deref(), Some("tk_abc"));
        assert_eq!(token_from("n8n:tk_abc,admin:tk_def").as_deref(), Some("tk_abc"));
        assert_eq!(token_from("\n"), None);
        assert_eq!(token_from(""), None);
    }

    #[test]
    fn one_message_lists_every_due_window() {
        let d = due(
            "@1\tw\t1\tfix\twaiting\t400\t\n@2\to\t2\tdep\tblocked\t100\t\n",
            1000,
        );
        let (title, body) = message(&d, 1000);
        assert_eq!(title, "2 agents need you");
        assert_eq!(body, "w:1 fix · waiting 10m\no:2 dep · blocked 15m");
    }
}
