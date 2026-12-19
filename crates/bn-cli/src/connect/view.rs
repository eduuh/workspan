//! A managed view is a tmux pane running this binary, not a shell command or a daemon.
use super::{
    existing_session, run_ssh_with_live_stderr, ssh_command, INTERACTIVE_SSH_OPTIONS, REMOTE_PATH,
    REMOTE_TMUX_SESSION,
};
use bn_core::tmux::{tmux_command, tmux_run, tmux_try, TmuxError};
use std::process::Command;
use std::time::Duration;

pub(super) fn run(alias: &str, session: Option<&str>, read_only: bool, supervise: bool) {
    if !crate::cmd::agent::safe_ssh_host(alias)
        || session.is_some_and(|s| !crate::cmd::agent::safe_ssh_host(s) || s.starts_with('@'))
    {
        crate::fail("workspan connect: invalid host or tmux session name");
    }
    let view = View {
        alias,
        session,
        read_only,
    };
    let result = if supervise {
        view.supervise()
    } else {
        view.focus()
    };
    if let Err(error) = result {
        crate::fail(&format!("workspan connect: {alias}: {error}"));
    }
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

    fn find(&self) -> Result<Option<String>, String> {
        let listing = match tmux_try(&[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}\t#{pane_dead}\t#{pane_pid}\t#{@workspan_ssh}",
        ]) {
            Ok(listing) => listing,
            Err(TmuxError::NoServer) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let key = self.key();
        Ok(listing.lines().find_map(|line| {
            let mut fields = line.split('\t');
            let (pane, dead, pid, owner) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            // A respawned pane can retain its options but no longer hosts our supervisor.
            (dead == "0" && owner == format!("{pid}:{key}")).then(|| pane.to_owned())
        }))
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
            if let Some(pane) = self.find()? {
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

    fn ssh(&self, retry: bool) -> Command {
        let mut cmd = ssh_command(INTERACTIVE_SSH_OPTIONS);
        cmd.args(["-o", "ControlPath=none", "-o", "ClearAllForwardings=yes"]);
        if retry {
            cmd.args(["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes"]);
        }
        cmd.args(["-t", self.alias]);
        cmd
    }

    fn supervise(&self) -> Result<(), String> {
        let pane = std::env::var("TMUX_PANE").map_err(|_| "managed views require tmux")?;
        let mut retry = false;
        let mut delay = 1;
        loop {
            let mut cmd = self.ssh(retry);
            let create = !retry && !self.read_only && self.session.is_none();
            if create {
                cmd.arg(format!(
                    "{REMOTE_PATH} exec tmux new-session -A -s {REMOTE_TMUX_SESSION}"
                ));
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
                let status = self.ssh(false).status().map_err(|e| e.to_string())?;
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
            let screen = tmux_try(&[
                "display-message",
                "-p",
                "-t",
                &pane,
                "#{pane_id}:#{alternate_on}",
            ])
            .map_err(|e| e.to_string())?;
            if screen.trim() == format!("{pane}:1") {
                retry = true;
                delay = 1;
                eprint!("\x1b[?1049l\x1b[0m\x1b[?25h");
            } else if !retry || screen.trim() != format!("{pane}:0") {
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
