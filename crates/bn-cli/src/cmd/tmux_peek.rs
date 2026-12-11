//! `workspan tmux-peek [--window <id>]` — look at an agent's screen and answer it without leaving
//! the window you are in.
//!
//! Runs inside a `display-popup` (`prefix a`, or right-click an item on the second status row).
//! It prints the bottom of the agent pane's screen, with colours, under a one-line header, then
//! reads one line. A non-empty line is typed into that pane and followed by Enter; an empty line
//! closes the popup and sends nothing. `:j` jumps to the window instead.
//!
//! `--key Enter|Escape` skips the popup and sends just that key: the status-bar menu's one-click
//! Approve and Reject.
//!
//! Without `--window` it peeks at the window `prefix Tab` would jump to.
use crate::*;

/// What the reply line asks for.
#[derive(Debug, PartialEq)]
pub(crate) enum Reply<'a> {
    Close,
    Jump,
    Send(&'a str),
}

pub(crate) fn parse_reply(line: &str) -> Reply<'_> {
    let line = line.trim_end_matches(['\r', '\n']);
    match line.trim() {
        "" => Reply::Close,
        ":j" => Reply::Jump,
        _ => Reply::Send(line),
    }
}

/// The pane to peek at in a window: the first pane whose own agent wants a human
/// (`@bn_pane_agent`), else the window's active pane. Rows are `pane_id\tactive\t@bn_pane_agent`.
pub(crate) fn pick_pane(rows: &str) -> Option<&str> {
    let parsed: Vec<[&str; 3]> = rows
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(3, '\t').collect();
            <[&str; 3]>::try_from(f).ok()
        })
        .collect();
    let wants = |s: &str| {
        matches!(
            s,
            "waiting" | "needs-decision" | "blocked" | "failed" | "limited"
        )
    };
    parsed
        .iter()
        .find(|[_, _, agent]| wants(agent))
        .or_else(|| parsed.iter().find(|[_, active, _]| *active == "1"))
        .map(|[id, _, _]| *id)
}

/// Rows of the popup's terminal (`stty size` on the inherited tty); 24 when it cannot be read.
fn term_rows() -> usize {
    std::process::Command::new("stty")
        .arg("size")
        .stdin(std::process::Stdio::inherit())
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .filter(|&r: &usize| r > 0)
        .unwrap_or(24)
}

/// The keys `--key` may send: the one-click answers from the status-bar menu. Enter takes the
/// prompt's highlighted choice (Claude Code and Copilot highlight "Yes"); Escape rejects a
/// permission prompt or interrupts a running turn.
pub(crate) fn allowed_key(key: &str) -> bool {
    matches!(key, "Enter" | "Escape")
}

/// The pane in `wid` to act on, per [`pick_pane`].
pub(crate) fn target_pane(wid: &str) -> Option<String> {
    let rows = crate::proc::tmux_raw(&[
        "list-panes",
        "-t",
        wid,
        "-F",
        "#{pane_id}\t#{pane_active}\t#{@bn_pane_agent}",
    ])
    .unwrap_or_default();
    pick_pane(&rows).map(str::to_string)
}

pub(crate) fn emit_tmux_peek(window: Option<String>, key: Option<String>) {
    let Some(wid) = window.or_else(crate::jump::next_window_id) else {
        if key.is_none() {
            println!("✓ nothing needs you");
            std::thread::sleep(std::time::Duration::from_millis(900));
        }
        return;
    };
    let Some(pane) = target_pane(&wid) else {
        if key.is_none() {
            println!("window {wid} is gone");
            std::thread::sleep(std::time::Duration::from_millis(900));
        }
        return;
    };
    // `--key`: no popup, just the one keypress (the status-bar menu's Approve / Reject).
    if let Some(key) = key {
        if allowed_key(&key) {
            let _ = crate::proc::tmux_raw(&["send-keys", "-t", &pane, &key]);
        } else {
            eprintln!("tmux-peek: --key takes Enter or Escape, not {key:?}");
        }
        return;
    }
    let head = crate::proc::tmux_raw(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{session_name}:#{window_index} #{?@window_label,#{@window_label},#{?@bn_branch,#{@bn_branch},#{window_name}}} · #{?@bn_agent,#{@bn_agent},idle}",
    ])
    .unwrap_or_default();
    let screen =
        crate::proc::tmux_raw(&["capture-pane", "-p", "-e", "-J", "-t", &pane]).unwrap_or_default();
    // Trailing blank rows are the unused bottom of the pane; the useful text sits above them.
    let lines: Vec<&str> = screen.trim_end().lines().collect();
    let room = term_rows().saturating_sub(4).max(1);
    let ink = style::Ink::always();
    println!("{}", ink.tone(style::Tone::Accent, head.trim()));
    for l in &lines[lines.len().saturating_sub(room)..] {
        println!("{l}\x1b[0m");
    }
    print!(
        "{} ",
        ink.tone(style::Tone::Meta, "reply ▸ (Enter alone closes, :j jumps)")
    );
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let mut buf = String::new();
    if std::io::stdin().read_line(&mut buf).is_err() {
        return;
    }
    match parse_reply(&buf) {
        Reply::Close => {}
        Reply::Jump => {
            crate::jump::remember_origin(&wid);
            let _ = crate::proc::tmux_raw(&["switch-client", "-t", &wid]);
        }
        Reply::Send(text) => {
            // -l types the text literally; Enter goes separately so it is a key, not text.
            let _ = crate::proc::tmux_raw(&["send-keys", "-t", &pane, "-l", text]);
            let _ = crate::proc::tmux_raw(&["send-keys", "-t", &pane, "Enter"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_line_closes_and_text_is_sent_as_typed() {
        assert_eq!(parse_reply("\n"), Reply::Close);
        assert_eq!(parse_reply("   \n"), Reply::Close);
        assert_eq!(parse_reply(":j\n"), Reply::Jump);
        assert_eq!(parse_reply("yes, go ahead\n"), Reply::Send("yes, go ahead"));
        assert_eq!(parse_reply("2\r\n"), Reply::Send("2"));
    }

    #[test]
    fn the_pane_whose_agent_wants_you_beats_the_active_one() {
        let rows = "%1\t1\tworking\n%2\t0\twaiting\n";
        assert_eq!(pick_pane(rows), Some("%2"));
    }

    #[test]
    fn only_the_two_answer_keys_may_be_sent() {
        assert!(allowed_key("Enter") && allowed_key("Escape"));
        assert!(!allowed_key("C-c") && !allowed_key("rm -rf"));
    }

    #[test]
    fn with_no_agent_waiting_the_active_pane_is_used() {
        assert_eq!(pick_pane("%1\t0\t\n%2\t1\t\n"), Some("%2"));
        assert_eq!(pick_pane(""), None);
    }
}
