//! How workspan talks to an agent, once [`super::channel`] has worked out *which* agent it is.
//!
//! workspan has long conflated three things into one string: which agent, which tmux window, and how to
//! reach it. The first is answered well by [`AgentChannel`](super::channel::AgentChannel) and its
//! tier ladder. This module is the third — and it exists because those three stop being the same
//! object the moment an agent runs inside an editor rather than directly in a pane. The window is
//! still there (it runs the editor) and everything keyed on the window stays correct; only the
//! *delivery* changes.
//!
//! Today there is exactly one implementation, [`TmuxTransport`], and it emits the same tmux
//! commands the call sites emitted inline. That is the point of landing it on its own: the seam is
//! provably behaviour-preserving before anything new hangs off it.
//!
//! Deliberately **not** in this trait:
//!
//! - **presence** — "is a human looking at this?" is a property of the *window*, not the agent, and
//!   already lives in [`crate::tmux`];
//! - **kill and spawn** — container operations. A site that types a shell command to *start* a
//!   harness is not steering an agent, even though it also calls `send-keys`;
//! - **paste-versus-type** — that distinction only exists because tmux's `send-keys` is
//!   character-by-character. It is an implementation detail of one transport, not a concept the
//!   callers should carry.

use crate::agent::channel::AgentEndpoint;

/// A key or chunk of input to deliver to an agent.
///
/// High level on purpose: each transport realizes these its own way. `Text` is one concept with two
/// realizations — tmux stages it through a paste buffer so a TUI cannot mangle a character-by-
/// character type, while an editor-hosted agent takes a single atomic write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// A whole message, delivered as one block.
    Text(String),
    /// A raw carriage return (0x0d), not the named `Enter` key — Copilot's compose TUI was observed
    /// to swallow the named key and leave the message unsent.
    Submit,
    Escape,
    /// A single digit, for answering a numbered prompt.
    Digit(u8),
    /// Cursor keys, for a menu chosen by moving a `❯` rather than typing a number.
    Up,
    Down,
    /// Queue a message typed while the agent is mid-turn. Copilot leaves it in the box on Enter
    /// and queues it on Ctrl+Q (its `ctrl+q enqueue` hint).
    Enqueue,
}

impl Key {
    /// The tmux key name for a key sent with plain `send-keys` (not `Text`, not the raw `Submit`).
    pub fn tmux_key(&self) -> Option<String> {
        match self {
            Key::Escape => Some("Escape".into()),
            Key::Digit(d) => Some(d.to_string()),
            Key::Up => Some("Up".into()),
            Key::Down => Some("Down".into()),
            Key::Enqueue => Some("C-q".into()),
            Key::Text(_) | Key::Submit => None,
        }
    }
}

/// Whether an agent is still there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    Live,
    /// Reachable, but the agent's process is gone.
    Exited,
    /// The transport itself could not be reached.
    Unreachable,
}

/// The programs an agent runs as. A pane whose processes include none of these is a shell, an
/// editor or a finished agent, even when its window is named and stamped for one, and a message
/// typed into it is lost (or run as a shell command).
pub const HARNESS_BINS: &[&str] = &["claude", "copilot", "codex", "gemini", "opencode"];

/// Whether any process at or under one of `roots` runs an agent harness. `ps` is the output of
/// `ps -eo pid=,ppid=,args=`; the program is the basename of each process's first argument, since
/// Copilot shows up as `node`'s child `MainThread` by name but `copilot ...` by arguments.
pub fn tree_runs_agent(ps: &str, roots: &[u32]) -> bool {
    let rows: Vec<(u32, u32, &str)> = ps
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let ppid = it.next()?.parse().ok()?;
            let prog = it.next().unwrap_or("");
            Some((pid, ppid, prog.rsplit('/').next().unwrap_or(prog)))
        })
        .collect();
    let mut seen: Vec<u32> = roots.to_vec();
    let mut i = 0;
    while i < seen.len() {
        let pid = seen[i];
        if rows
            .iter()
            .any(|(p, _, prog)| *p == pid && HARNESS_BINS.contains(prog))
        {
            return true;
        }
        for (child, parent, _) in &rows {
            if *parent == pid && !seen.contains(child) {
                seen.push(*child);
            }
        }
        i += 1;
    }
    false
}

/// [`Liveness`] from a pane's process ids and a `ps` listing: no pane is `Unreachable`, a pane
/// with no harness under it is `Exited`. Without a listing (no `ps`) a pane counts as live.
pub fn pane_liveness(pane_pids: &[u32], ps: Option<&str>) -> Liveness {
    if pane_pids.is_empty() {
        return Liveness::Unreachable;
    }
    match ps {
        Some(ps) if !tree_runs_agent(ps, pane_pids) => Liveness::Exited,
        _ => Liveness::Live,
    }
}

/// `ps -eo pid=,ppid=,args=` on this machine, when it runs.
pub fn local_ps() -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-eo", "pid=,ppid=,args="])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// One way of talking to a live agent.
pub trait AgentTransport {
    /// Deliver a key plan. `false` means it did not land.
    fn write_keys(&self, keys: &[Key]) -> bool;

    /// The agent's last `lines` rendered lines, newest last.
    fn read_screen(&self, lines: usize) -> Option<Vec<String>>;

    /// Whether the agent is still reachable.
    fn liveness(&self) -> Liveness;
}

/// The transport for a resolved endpoint.
pub fn transport_for(endpoint: &AgentEndpoint) -> Box<dyn AgentTransport> {
    match endpoint {
        AgentEndpoint::TmuxPane(target) => Box::new(TmuxTransport::new(target)),
    }
}

/// Talking to an agent that *is* a tmux pane.
pub struct TmuxTransport {
    /// The `=session:window` form, so a name can never fnmatch its way into a neighbouring pane.
    target: String,
}

/// What a pane runs when it is not the agent: an editor split beside it, or a bare shell.
const NOT_AGENT: &[&str] = &[
    "nvim", "vim", "vi", "hx", "emacs", "nano", "less", "man", "zsh", "bash", "sh", "fish",
];

/// Of a window's panes (`list-panes -F '#{pane_id}\t#{pane_current_command}\t#{pane_active}'`), the
/// one the agent runs in: the active pane when it is not an editor or a shell, else the first that
/// is not. `None` when nothing qualifies, and the caller keeps the window target.
pub fn pick_agent_pane(rows: &str) -> Option<String> {
    let panes: Vec<(&str, &str, bool)> = rows
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            Some((f.next()?, f.next()?, f.next() == Some("1")))
        })
        .collect();
    let agent = |cmd: &str| !NOT_AGENT.contains(&cmd);
    panes
        .iter()
        .find(|(_, cmd, active)| *active && agent(cmd))
        .or_else(|| panes.iter().find(|(_, cmd, _)| agent(cmd)))
        .map(|(id, _, _)| id.to_string())
}

/// The pane to pin a window's transport to, from its `list-panes` rows (id, command, active,
/// floating), or `None` to keep the window target.
///
/// A floating pane is never the agent: it is the diff editor, an ssh picker, a scratch shell, and
/// while it is open it is the active pane, so the window target would deliver straight into it.
/// Floats are dropped first. What is left is pinned as before when there are several panes; when
/// a float was hiding a single pane, that pane is pinned outright.
pub fn pin_pane(rows: &str) -> Option<String> {
    let id = |row: &str| row.split('\t').next().unwrap_or("").to_string();
    let tiled: Vec<&str> = rows
        .lines()
        .filter(|l| l.split('\t').nth(3) != Some("1"))
        .collect();
    let had_float = tiled.len() < rows.lines().count();
    match tiled.as_slice() {
        [] => None,
        [only] => had_float.then(|| id(only)),
        many => pick_agent_pane(&many.join("\n")).or_else(|| had_float.then(|| id(many[0]))),
    }
}

impl TmuxTransport {
    /// A window target resolves to tmux's *active* pane, and in a dispatched window that is often
    /// the editor split beside the agent: a message typed there landed in nvim and the agent never
    /// saw it (2026-10-08). So a window with several panes is pinned to its agent pane here.
    pub fn new(target: &str) -> TmuxTransport {
        let exact = crate::tmux::exact_target(target);
        let pane = (!target.starts_with('%'))
            .then(|| {
                crate::tmux::tmux_raw(&[
                    "list-panes",
                    "-t",
                    &exact,
                    "-F",
                    "#{pane_id}\t#{pane_current_command}\t#{pane_active}\t#{pane_floating_flag}",
                ])
            })
            .flatten()
            .and_then(|rows| pin_pane(&rows));
        TmuxTransport {
            target: pane.unwrap_or(exact),
        }
    }

    /// The buffer name used to stage a `Text` key. Per-target so two concurrent steers cannot
    /// clobber each other's message.
    fn buffer_name(&self) -> String {
        format!(
            "bn-{}",
            self.target
                .trim_start_matches('=')
                .replace(['=', ':', '/', '.'], "-")
        )
    }
}

/// How long a paste is given to land before a `Submit` that follows it in the same batch. Without
/// it the CR can reach a TUI still processing the paste and be taken as part of it. Matches the
/// pause `workspan agent send` already takes between its paste and its first submit.
pub const PASTE_SETTLE_MS: u64 = 120;

impl TmuxTransport {
    /// Deliver `keys` in order, stopping at the first that fails. The old loop carried on past a
    /// failed paste and still sent the CR, which pressed Enter on whatever was already in the box.
    ///
    /// This proves tmux accepted every key, not that the harness acted on them: whether a message
    /// left the composer is read from the pane by the caller (`workspan agent send` polls for it and
    /// retries the submit), because what "left the composer" looks like differs per harness.
    pub fn try_write_keys(&self, keys: &[Key]) -> Result<(), crate::tmux::TmuxError> {
        crate::tmux::warn_if_old_tmux();
        let mut after_text = false;
        for key in keys {
            if after_text && *key == Key::Submit {
                std::thread::sleep(std::time::Duration::from_millis(PASTE_SETTLE_MS));
            }
            self.write_key(key)?;
            after_text = matches!(key, Key::Text(_));
        }
        Ok(())
    }

    fn write_key(&self, key: &Key) -> Result<(), crate::tmux::TmuxError> {
        use crate::tmux::tmux_try;
        match key {
            // Staged through a buffer and pasted as one block: a character-by-character
            // `send-keys` lets an autosuggest/highlight TUI mangle the message. `--` guards a
            // leading `-` in the text from being read as a flag; `-d` deletes the buffer after.
            Key::Text(text) => {
                let buf = self.buffer_name();
                tmux_try(&["set-buffer", "-b", &buf, "--", text])?;
                tmux_try(&["paste-buffer", "-d", "-b", &buf, "-t", &self.target]).inspect_err(
                    |_| {
                        // `-d` only fires on a paste that happened; don't leave the message staged.
                        let _ = tmux_try(&["delete-buffer", "-b", &buf]);
                    },
                )?;
            }
            // The literal CR byte rather than the named key (#306).
            Key::Submit => {
                tmux_try(&["send-keys", "-t", &self.target, "-H", "0d"])?;
            }
            key => {
                let name = key.tmux_key().ok_or_else(|| {
                    crate::tmux::TmuxError::Failed(format!("no tmux key for {key:?}"))
                })?;
                tmux_try(&["send-keys", "-t", &self.target, &name])?;
            }
        }
        Ok(())
    }
}

impl AgentTransport for TmuxTransport {
    fn write_keys(&self, keys: &[Key]) -> bool {
        let result = self.try_write_keys(keys);
        let ok = result.is_ok();
        crate::tmux::warn_unreachable("agent send", result);
        ok
    }

    fn read_screen(&self, lines: usize) -> Option<Vec<String>> {
        let raw = crate::tmux::tmux_raw(&["capture-pane", "-p", "-t", &self.target])?;
        Some(tail(&raw, lines))
    }

    fn liveness(&self) -> Liveness {
        // `list-panes`, not `display-message`: for `=session:=window` naming a window that doesn't
        // exist, tmux 3.7's `display-message` falls back to the session's *current* window and
        // exits 0, so every name in a live session read as Live. `list-panes` fails as it should.
        // A window is not enough either: one whose agent exited back to its shell took the next
        // message as a shell command, so a harness has to be running in it.
        crate::tmux::warn_if_old_tmux();
        let pids: Vec<u32> =
            crate::tmux::tmux_raw(&["list-panes", "-t", &self.target, "-F", "#{pane_pid}"])
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.trim().parse().ok())
                .collect();
        pane_liveness(&pids, local_ps().as_deref())
    }
}

/// The last `lines` non-empty-trailing lines of a captured screen.
///
/// `capture-pane` right-pads to the pane height, so a naive tail is mostly blanks. Trailing blank
/// lines are dropped before counting.
pub fn tail(raw: &str, lines: usize) -> Vec<String> {
    let mut rows: Vec<&str> = raw.lines().map(|l| l.trim_end()).collect();
    while rows.last().is_some_and(|l| l.is_empty()) {
        rows.pop();
    }
    let start = rows.len().saturating_sub(lines);
    rows[start..].iter().map(|s| s.to_string()).collect()
}

#[cfg(test)]
mod tail_tests {
    use super::*;

    #[test]
    fn tail_keeps_the_last_lines() {
        for (label, raw, n, expected) in [
            // `capture-pane` pads to the pane height, so counting raw lines would return mostly
            // blanks and push the actual output out of the window a classifier looks at.
            (
                "trailing blank padding is dropped before counting",
                "one\ntwo\nthree\n\n\n\n",
                2,
                &["two", "three"][..],
            ),
            (
                "asking for more than there is returns everything",
                "a\nb",
                99,
                &["a", "b"][..],
            ),
            ("an empty capture yields nothing", "\n\n\n", 5, &[][..]),
        ] {
            assert_eq!(tail(raw, n), expected, "{label}");
        }
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;

    #[test]
    fn both_halves_of_the_target_are_anchored() {
        // This used to assert `=bn:feat` — which anchors only the SESSION. tmux still resolves the
        // window half as an fnmatch pattern, so with windows `feat` and `feat-two` open, every
        // write this transport makes (paste-buffer, send-keys, Escape, a menu digit) could land in
        // `feat-two`. Verified against tmux 3.6: `set-window-option -t '=s:feat'` wrote onto
        // `feat-two`. `exact_target` anchors both halves, which is the whole point of it.
        assert_eq!(TmuxTransport::new("bn:feat").target, "=bn:=feat");
    }

    #[test]
    fn each_target_stages_text_in_its_own_buffer() {
        // Two concurrent steers must not clobber each other's pending message.
        let a = TmuxTransport::new("bn:feat").buffer_name();
        let b = TmuxTransport::new("bn:other").buffer_name();
        assert_ne!(a, b);
        assert!(!a.contains(':'), "buffer names must not carry tmux syntax");
        // The anchoring `=` is tmux syntax too, and it is now INSIDE the target, not just leading.
        assert!(!a.contains('='), "buffer names must not carry tmux syntax");
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::*;

    const PS: &str = "  100     1 -zsh\n  200   100 claude --settings {}\n  210   200 /usr/bin/workspan-mcp\n\
                      300     1 zsh\n  310   300 nvim notes.md\n\
                      400     1 zsh -c workspan agent launch copilot\n  410   400 /home/u/.local/bin/copilot --allow-all\n";

    #[test]
    fn pane_liveness_by_process_tree() {
        for (label, pids, ps, expected) in [
            (
                "a harness anywhere under the pane makes it live",
                &[100][..],
                Some(PS),
                Liveness::Live,
            ),
            (
                "copilot found by its path's basename",
                &[400][..],
                Some(PS),
                Liveness::Live,
            ),
            (
                "a shell or an editor is not an agent",
                &[300][..],
                Some(PS),
                Liveness::Exited,
            ),
            (
                "no pane is unreachable",
                &[][..],
                Some(PS),
                Liveness::Unreachable,
            ),
            ("no ps trusts the window", &[300][..], None, Liveness::Live),
        ] {
            assert_eq!(pane_liveness(pids, ps), expected, "{label}");
        }
    }
}

#[cfg(test)]
mod pick_agent_pane_tests {
    use super::{pick_agent_pane, pin_pane};

    #[test]
    fn pick_agent_pane_rows() {
        for (label, panes, expected) in [
            (
                "the agent wins over an active editor split",
                "%12\tnode\t0\n%13\tnvim\t1\n",
                Some("%12"),
            ),
            (
                "an active agent pane is kept",
                "%1\tzsh\t0\n%2\tclaude\t1\n",
                Some("%2"),
            ),
            (
                "shells are skipped",
                "%1\tzsh\t1\n%2\tcopilot\t0\n",
                Some("%2"),
            ),
            (
                "nothing but editors and shells keeps the window",
                "%1\tzsh\t1\n%2\tnvim\t0\n",
                None,
            ),
        ] {
            assert_eq!(pick_agent_pane(panes).as_deref(), expected, "{label}");
        }
    }

    #[test]
    fn pin_pane_rows() {
        for (label, panes, expected) in [
            // One agent pane under a modal diff editor: the window target would be nvim.
            (
                "a float is never the agent",
                "%1\tclaude\t0\t0\n%9\tnvim\t1\t1\n",
                Some("%1"),
            ),
            // The Codespace diff floats `ssh`, which is not on the editor/shell list and used to win.
            (
                "a floating ssh is never the agent",
                "%1\tclaude\t0\t0\n%9\tssh\t1\t1\n",
                Some("%1"),
            ),
            // An agent that dropped to its shell still gets the message, not the float.
            (
                "an agent dropped to its shell beats the float",
                "%1\tzsh\t0\t0\n%9\tnvim\t1\t1\n",
                Some("%1"),
            ),
            // Editor split + agent + float: the agent among the tiled panes.
            (
                "the agent among the tiled panes",
                "%1\tnvim\t0\t0\n%2\tnode\t0\t0\n%9\tnvim\t1\t1\n",
                Some("%2"),
            ),
            (
                "one pane keeps the window target",
                "%1\tclaude\t1\t0\n",
                None,
            ),
            ("tmux before floating panes", "%1\tclaude\t1\t\n", None),
            (
                "without a float the agent still wins",
                "%12\tnode\t0\t0\n%13\tnvim\t1\t0\n",
                Some("%12"),
            ),
            (
                "without a float editors and shells keep the window",
                "%1\tzsh\t1\t0\n%2\tnvim\t0\t0\n",
                None,
            ),
        ] {
            assert_eq!(pin_pane(panes).as_deref(), expected, "{label}");
        }
    }
}
