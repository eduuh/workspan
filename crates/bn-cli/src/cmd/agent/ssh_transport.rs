//! The SSH tmux transport: steering an agent that runs in a tmux server on another machine.
//!
//! Split out of `cmd::agent` because it is one self-contained concern: how a `repo:branch` that
//! was launched with `--host` is reached. Callers keep using `agent::resolve_agent_transport` and
//! `agent::shared_ssh`, which `cmd::agent` re-exports.
use crate::*;

use super::{mesh, recorded_host, remote, resolve_agent_channel, resolve_tmux_target, tmux_exact_target};

fn ssh_tmux_command(args: &[&str]) -> String {
    std::iter::once(format!("{} tmux", mesh::REMOTE_PATH)) // finds a Mac's Homebrew tmux
        .chain(args.iter().map(|a| wt::shq(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Short tmux calls share one SSH connection per host instead of a handshake each: a remote
/// `workspan agent msg` is three calls, and through a Dev Tunnel every new connection costs seconds.
/// The socket path is the one tunnel-connect writes into `~/.ssh/config`, so a tunnel host's
/// existing master is reused; any other host gets one on first use.
const SSH_SHARED_CONNECTION: [&str; 6] = [
    "-o",
    "ControlMaster=auto",
    "-o",
    "ControlPath=~/.ssh/cm-%C",
    "-o",
    "ControlPersist=10m",
];

/// Set to `1` to print a line to stderr for every ssh a cross-machine call spawns, so its cost can
/// be counted (`BN_SSH_TRACE=1 workspan agent msg … 2>&1 | grep -c ssh-trace`).
const TRACE_ENV: &str = "BN_SSH_TRACE";

/// An ssh to `host` on its shared connection, key auth only, with the host already the last
/// argument: the caller adds the remote command. Every non-interactive cross-machine call goes
/// through here, which is what makes `BN_SSH_TRACE` a complete count.
pub(crate) fn shared_ssh(host: &str, connect_timeout_secs: u32) -> std::process::Command {
    if std::env::var(TRACE_ENV).is_ok_and(|v| v == "1") {
        eprintln!("ssh-trace: {host}");
    }
    let mut cmd = std::process::Command::new("ssh");
    cmd.args(["-o", "BatchMode=yes", "-o", &format!("ConnectTimeout={connect_timeout_secs}")])
        .args(SSH_SHARED_CONNECTION)
        .arg(host);
    cmd
}

fn ssh_tmux_output(host: &str, args: &[&str]) -> Option<std::process::Output> {
    shared_ssh(host, 10)
        .arg(ssh_tmux_command(args))
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
}

fn ssh_tmux_ok(host: &str, args: &[&str]) -> bool {
    ssh_tmux_output(host, args).is_some_and(|out| out.status.success())
}

/// A tmux transport that reaches a remote host over SSH first, then speaks to the remote tmux
/// server there. Used for `workspan agent launch --host` and the live steering path it unlocks.
struct SshTmuxTransport {
    host: String,
    target: String,
}

impl SshTmuxTransport {
    fn new(host: &str, target: &str) -> Self {
        Self {
            host: host.to_string(),
            target: remote::agent_pane(host, &tmux_exact_target(target)),
        }
    }

    fn buffer_name(&self) -> String {
        format!(
            "bn-{}-{}",
            self.host.replace(['=', ':', '/', '.'], "-"),
            self.target
                .trim_start_matches('=')
                .replace(['=', ':', '/', '.'], "-")
        )
    }
}

impl bn_core::agent::AgentTransport for SshTmuxTransport {
    fn write_keys(&self, keys: &[bn_core::agent::Key]) -> bool {
        // `all` stops at the first failure, as the local transport does: never a CR after a failed paste.
        keys.iter().all(|key| match key {
                bn_core::agent::Key::Text(text) => {
                    let buf = self.buffer_name();
                    ssh_tmux_ok(
                        &self.host,
                        &["set-buffer", "-b", &buf, "--", text],
                    ) && ssh_tmux_ok(
                        &self.host,
                        &["paste-buffer", "-d", "-b", &buf, "-t", &self.target],
                    )
                }
                bn_core::agent::Key::Submit => {
                    ssh_tmux_ok(&self.host, &["send-keys", "-t", &self.target, "-H", "0d"])
                }
                key => key.tmux_key().is_some_and(|k| {
                    ssh_tmux_ok(&self.host, &["send-keys", "-t", &self.target, &k])
                }),
        })
    }

    fn read_screen(&self, lines: usize) -> Option<Vec<String>> {
        let raw = ssh_tmux_output(&self.host, &["capture-pane", "-p", "-t", &self.target])?;
        if !raw.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&raw.stdout);
        Some(bn_core::agent::tail(stdout.as_ref(), lines))
    }

    fn liveness(&self) -> bn_core::agent::Liveness {
        // The window's panes and that machine's processes in one call, judged here the same way
        // as a local pane: a window with no harness running in it is `Exited`, not live.
        let remote = format!(
            "tmux list-panes -t {} -F '#{{pane_pid}}' && echo --- && ps -eo pid=,ppid=,args=",
            wt::shq(&self.target)
        );
        let Some(out) = shared_ssh(&self.host, 10)
            .arg(format!("{} sh -c {}", mesh::REMOTE_PATH, wt::shq(&remote)))
            .stdin(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
        else {
            return bn_core::agent::Liveness::Unreachable;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let (panes, ps) = text.split_once("---\n").unwrap_or((&text, ""));
        let pids: Vec<u32> = panes.lines().filter_map(|l| l.trim().parse().ok()).collect();
        bn_core::agent::pane_liveness(&pids, (!ps.trim().is_empty()).then_some(ps))
    }
}
/// The transport that can write to `target`.
///
/// A resolved `repo:branch` goes through the channel join first so future non-tmux endpoints can
/// hang off the same seam. Literal pane/window ids and anything the join cannot place fall back to
/// the exact tmux target the legacy write paths used.
pub(crate) fn resolve_agent_transport(cfg: &Config, target: &str) -> Box<dyn bn_core::agent::AgentTransport> {
    if target.starts_with(['=', '%', '@', '$']) {
        return Box::new(bn_core::agent::TmuxTransport::new(target));
    }
    if let Some((repo, branch)) = target.split_once(':') {
        if let Some(host) = recorded_host(cfg, repo, branch) {
            // The window a remote launch made there (agent/remote.rs): session <repo>, window named
            // after the branch. Resolving it against this machine's windows could pick a local one.
            let tmux = format!("{repo}:{}", bn_core::orchestrate::tmux_window_name(branch));
            return Box::new(SshTmuxTransport::new(&host, &tmux));
        }
        if let Some(endpoint) = resolve_agent_channel(cfg, repo, branch).endpoint() {
            return bn_core::agent::transport_for(&endpoint);
        }
    }
    Box::new(bn_core::agent::TmuxTransport::new(&resolve_tmux_target(cfg, target)))
}
