use anyhow::{ensure, Result};
use tmux_kit::tmux_try;

pub fn borders() -> Result<()> {
    let rows = tmux_try(&[
        "list-windows",
        "-a",
        "-F",
        "#{window_id} #{m:xx*,#{P:#{?pane_floating_flag,,x}}} #{pane-border-status}",
    ])?;
    for row in rows.lines() {
        let mut fields = row.split_whitespace();
        let (Some(window), Some(split)) = (fields.next(), fields.next()) else {
            continue;
        };
        let desired = if split == "1" { "top" } else { "off" };
        if fields.next() != Some(desired) {
            tmux_try(&[
                "set-window-option",
                "-t",
                window,
                "pane-border-status",
                desired,
            ])?;
        }
    }
    Ok(())
}

pub fn close(session: &str, client: &str) -> Result<()> {
    ensure!(
        session
            .strip_prefix('$')
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())),
        "expected a session ID"
    );
    let clients = tmux_try(&["list-clients", "-F", "#{session_id} #{client_name}"])?;
    ensure!(
        clients
            .lines()
            .any(|row| row.split_once(' ') == Some((session, client))),
        "client no longer in that session"
    );
    if tmux_try(&["switch-client", "-c", client, "-l"]).is_err() {
        // Closing the final session has no destination.
        if tmux_try(&["list-sessions", "-F", "#{session_id}"])?
            .lines()
            .count()
            > 1
        {
            tmux_try(&["switch-client", "-c", client, "-n"])?;
        }
    }
    // Never fall back to an untargeted kill: the client just moved.
    tmux_try(&["kill-session", "-t", session])?;
    Ok(())
}
