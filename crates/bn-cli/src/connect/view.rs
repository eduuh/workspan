//! A managed view is a tmux pane running this binary, not a shell command or a daemon.
use super::{
    existing_session, run_ssh_with_live_stderr, ssh_command, INTERACTIVE_SSH_OPTIONS, REMOTE_PATH,
    REMOTE_TMUX_SESSION,
};
use crate::cmd::machine::handoff;
use bn_core::tmux::{tmux_command, tmux_run, tmux_try};
use std::process::Command;
use std::time::Duration;

pub(super) fn run(alias: &str, session: Option<&str>, read_only: bool, supervise: bool) {
    if !crate::cmd::agent::safe_ssh_host(alias)
        || session.is_some_and(|s| !handoff::valid_session(s))
    {
        crate::fail("workspan connect: invalid host or tmux session name");
    }
    let view = View {
        alias,
        session,
        read_only,
    };
    let result = if supervise {
        view.supervise(false)
    } else {
        view.focus()
    };
    if let Err(error) = result {
        crate::fail(&format!("workspan connect: {alias}: {error}"));
    }
}

pub(crate) fn attach_agent(alias: &str, target: &str) -> ! {
    // The caller already received the peer's launch acknowledgement. Unlike
    // an initial login, even the first attach may be retried if the link drops.
    let view = View {
        alias,
        session: Some(target),
        read_only: false,
    };
    if let Err(e) = view.supervise(true) {
        crate::fail(&format!("workspan agent: {alias}: {e}"));
    }
    std::process::exit(0);
}

struct View<'a> {
    alias: &'a str,
    session: Option<&'a str>,
    read_only: bool,
}

impl View<'_> {
    fn key(&self) -> String {
        let mode = if self.read_only { "ro" } else { "rw" };
        format!(
            "{}:{}:{mode}",
            self.alias,
            self.session.unwrap_or(REMOTE_TMUX_SESSION)
        )
    }

    fn create(&self, label: &str) -> Result<String, String> {
        let key = self.key();
        let mut cmd = tmux_command(&[
            "new-session",
            "-dP",
            "-F",
            "#{pane_id} #{pane_pid}",
            "-s",
            label,
        ]);
        cmd.arg(std::env::current_exe().map_err(|e| e.to_string())?)
            .args(["machine", "connect", "--window", "--supervise", self.alias]);
        if let Some(session) = self.session {
            cmd.args(["--session", session]);
        }
        if self.read_only {
            cmd.arg("--read-only");
        }
        let out = cmd.output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        // A detached new-session leaves the caller's pane current. Tag only the
        // returned ID, never the current pane or a possibly normalized label.
        let row = String::from_utf8_lossy(&out.stdout);
        let (pane, pid) = row
            .trim()
            .split_once(' ')
            .ok_or("tmux returned no pane ID")?;
        tmux_try(&[
            "set-option",
            "-p",
            "-t",
            pane,
            "@workspan_ssh",
            &format!("{pid}:{key}"),
        ])
        .map_err(|e| e.to_string())?;
        Ok(pane.to_owned())
    }

    fn focus(&self) -> Result<(), String> {
        let label = format!("host:{}", self.key());
        let mut candidate = label.clone();
        let mut suffix = 1;
        let pane = loop {
            if let Some(pane) = handoff::find_live(&self.key()).map_err(|e| e.to_string())? {
                break pane;
            }
            match self.create(&candidate) {
                Ok(pane) => break pane,
                // Never adopt or replace a dead, respawned or unrelated session.
                Err(e) if e.contains("duplicate session") => {
                    suffix += 1;
                    candidate = format!("{label}-{suffix}");
                }
                Err(e) => return Err(e),
            }
        };
        if let Err(e) = handoff::remember(
            self.alias,
            self.session.unwrap_or(REMOTE_TMUX_SESSION),
            self.read_only,
        ) {
            eprintln!("workspan: could not save managed view for resume: {e}");
        }
        let verb = if std::env::var_os("TMUX").is_some() {
            "switch-client"
        } else {
            "attach-session"
        };
        if !tmux_run(&[verb, "-t", &pane]) {
            return Err(format!("could not focus managed pane {pane}"));
        }
        Ok(())
    }

    fn ssh(&self, retry: bool, force_tty: bool) -> Command {
        let mut cmd = ssh_command(INTERACTIVE_SSH_OPTIONS);
        cmd.args(["-o", "ControlPath=none", "-o", "ClearAllForwardings=yes"]);
        if retry {
            cmd.args(["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes"]);
        }
        cmd.args([if force_tty { "-tt" } else { "-t" }, self.alias]);
        cmd
    }

    fn supervise(&self, launched: bool) -> Result<(), String> {
        let pane = std::env::var("TMUX_PANE").ok();
        if pane.is_none() && !launched {
            return Err("managed views require tmux".into());
        }
        let mut retry = false;
        let mut delay = 1;
        loop {
            let mut cmd = self.ssh(retry, launched);
            let create = !retry && !self.read_only && self.session.is_none();
            if create {
                cmd.arg(format!(
                    "{REMOTE_PATH} exec tmux new-session -A -s {REMOTE_TMUX_SESSION}"
                ));
            } else if let Some(window) = self.session.filter(|s| s.contains(':')) {
                let target = bn_core::tmux::exact_target(window);
                let mut args = vec!["tmux", "attach-session"];
                if self.read_only {
                    args.push("-r");
                }
                args.extend(["-t", &target]);
                cmd.arg(bn_core::worker::transport::build_remote_command(&args));
            } else {
                cmd.arg(existing_session(
                    self.session.unwrap_or(REMOTE_TMUX_SESSION),
                    self.read_only,
                ));
            }
            let run = run_ssh_with_live_stderr(cmd).map_err(|e| e.to_string())?;
            if run.status.success() {
                return Ok(());
            }
            if create && run.status.code() == Some(127) {
                // A plain login shell has no persistent target to reattach.
                let status = self.ssh(false, false).status().map_err(|e| e.to_string())?;
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("login exited: {status}"))
                };
            }
            if run.status.code() != Some(255) || !transport_loss(&run.stderr) {
                return Err(format!("SSH stopped: {}", run.status));
            }
            // Nested tmux enters the alternate screen on attach. A transport
            // failure leaves it set; a failed initial handshake never enters it.
            let attached = pane.as_deref().is_some_and(|id| {
                tmux_try(&[
                    "display-message",
                    "-p",
                    "-t",
                    id,
                    "#{pane_id}:#{alternate_on}",
                ])
                .is_ok_and(|s| s.trim() == format!("{id}:1"))
            });
            if attached {
                retry = true;
                delay = 1;
                eprint!("\x1b[?1049l\x1b[0m\x1b[?25h");
            } else if launched {
                retry = true;
            } else if !retry {
                return Err("SSH failed before attachment".into());
            }
            eprintln!(
                "workspan: lost {}; reattaching in {delay}s (Ctrl-C to stop)",
                self.alias
            );
            std::thread::sleep(Duration::from_secs(delay));
            delay = (delay * 2).min(30);
        }
    }
}

fn transport_loss(stderr: &[u8]) -> bool {
    let error = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if [
        "permission denied",
        "authentication failed",
        "host key",
        "host identification",
        "killed by signal",
        "disconnected by user",
    ]
    .iter()
    .any(|reason| error.contains(reason))
    {
        return false;
    }
    [
        "broken pipe",
        "connection reset",
        "closed by remote host",
        "connection refused",
        "timed out",
        "timeout, server",
        "network is unreachable",
        "no route to host",
        "could not resolve hostname",
    ]
    .iter()
    .any(|reason| error.contains(reason))
}

#[cfg(test)]
mod tests {
    use super::transport_loss;

    #[test]
    fn terminal_errors_override_a_later_transport_diagnostic() {
        for reason in [
            "Permission denied",
            "REMOTE HOST IDENTIFICATION HAS CHANGED",
            "Killed by signal 2",
        ] {
            assert!(!transport_loss(
                format!("{reason}\nConnection reset by peer").as_bytes()
            ));
        }
    }
}
