//! Reaching an agent on another machine of the mesh.
//!
//! `workspan agent msg repo:branch` used to reach only a pane on this machine, or on the machine an
//! agent was launched to from here (`agent-host:` in the note). An agent on machine B could
//! therefore never answer the coordinator on machine A. When the target has no live window here,
//! this asks every mesh host (the `# >>> bn tunnel <machine> >>>` blocks tunnel-connect writes into
//! `~/.ssh/config`, and the `# >>> bn mesh <machine> >>>` blocks `workspan machine join` writes for a
//! plain-ssh node) for its live agents, and hands the message to the one machine that has the
//! target, where that machine's own `workspan agent msg` finds the pane and confirms the submit.
//!
//! The relayed call carries `BN_MSG_NO_MESH=1`, so a target that has gone by then is refused there
//! instead of being bounced on to a third machine or back here.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) mod directory;
pub(crate) mod place;

/// Set on a relayed `workspan agent msg`, so the receiving machine never relays it again.
pub(crate) const NO_MESH_ENV: &str = "BN_MSG_NO_MESH";

/// How long one machine gets to list its agents. A host whose tunnel is down usually refuses at
/// once; one whose relay hangs would otherwise hold up the message.
const LIVE_DEADLINE: Duration = Duration::from_secs(12);

/// A remote non-login shell does not read the profile, so every place workspan installs to, and tmux's
/// Homebrew prefix on a Mac, go on PATH by hand. `~/.local/bin` alone missed the default install
/// (`~/.bn/bin`, or `~/.bin` on an older machine), and the host was skipped as "not found".
pub(crate) const REMOTE_PATH: &str =
    "export PATH=\"$HOME/.bn/bin:$HOME/.bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\";";

/// Where the message went, or why it could not.
pub(crate) enum Relay {
    /// Handed to `host`; its `workspan agent msg` exited with this code (its output already printed).
    Sent { code: i32 },
    /// No mesh host has the target live. `searched` names the machines that answered,
    /// `unreachable` the ones that did not (down, or no workspan there).
    NotFound {
        searched: Vec<String>,
        unreachable: Vec<String>,
    },
    /// More than one machine has it live; guessing could message the wrong agent.
    Ambiguous { hosts: Vec<String> },
}

/// Machines this one reaches through the managed blocks in an ssh config: tunnel-connect's
/// (`workspan tunnel`), `workspan machine join`'s (`workspan mesh`) and `workspan machine tailnet`'s.
/// A machine with several is listed once. One whose only block is a tailnet block and that the
/// last tailnet sync found unreachable (`down`) is left out, so a message does not wait on an
/// offline laptop.
pub(crate) fn tunnel_hosts_in(ssh_config: &str, down: &[String]) -> Vec<String> {
    let mut hosts: Vec<(String, bool)> = Vec::new();
    for (host, tailnet_only) in ssh_config
        .lines()
        .filter_map(|line| {
            line.strip_prefix("# >>> bn tunnel ")
                .or_else(|| line.strip_prefix("# >>> bn mesh "))
                .map(|rest| (rest, false))
                .or_else(|| {
                    line.strip_prefix(bn_core::tailnet::BLOCK_OPEN)
                        .map(|rest| (rest, true))
                })
        })
        .filter_map(|(rest, t)| Some((rest.split_whitespace().next()?, t)))
        .filter(|(h, _)| super::safe_ssh_host(h))
    {
        match hosts.iter_mut().find(|(h, _)| h.eq_ignore_ascii_case(host)) {
            Some(seen) => seen.1 &= tailnet_only,
            None => hosts.push((host.to_string(), tailnet_only)),
        }
    }
    hosts
        .into_iter()
        .filter(|(h, tailnet_only)| {
            !(*tailnet_only && down.iter().any(|d| d.eq_ignore_ascii_case(h)))
        })
        .map(|(h, _)| h)
        .collect()
}

pub(crate) fn tunnel_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let path = std::path::Path::new(&home).join(".ssh").join("config");
    tunnel_hosts_in(
        &std::fs::read_to_string(path).unwrap_or_default(),
        &crate::cmd::tailnet::unreachable(),
    )
}

/// Whether one `workspan agent live --json` row is `target` with a live window.
pub(crate) fn agent_matches(a: &serde_json::Value, target: &str) -> bool {
    // `target` is the tmux `session:window` once a window is joined, which is often not
    // `repo:branch` (a pooled slot, a window named by hand), so the stamps decide too.
    let stamped = format!(
        "{}:{}",
        a["repo"].as_str().unwrap_or(""),
        a["branch"].as_str().unwrap_or("")
    );
    (a["target"].as_str() == Some(target) || stamped.eq_ignore_ascii_case(target))
        && a["has_window"].as_bool().unwrap_or(false)
}

fn ssh(host: &str, remote: &str) -> Command {
    let mut cmd = super::shared_ssh(host, 8);
    cmd.arg(remote);
    cmd
}

/// Wait for `child` until `deadline`, then kill it. Its stdout, when it finished in time.
fn finish_by(mut child: Child, deadline: Instant) -> Option<String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Every host's reply to `remote` (one ssh each, all at once); `None` for a host that did not
/// answer in time or failed.
pub(crate) fn ask_all(hosts: &[String], remote: &str) -> Vec<(String, Option<String>)> {
    let deadline = Instant::now() + LIVE_DEADLINE;
    // Collected on purpose: every ssh must be spawned before the first is waited on, or the hosts
    // would be asked one after another instead of at once.
    #[allow(clippy::needless_collect)]
    let children: Vec<(String, Option<Child>)> = hosts
        .iter()
        .map(|h| {
            let child = ssh(h, remote)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok();
            (h.clone(), child)
        })
        .collect();
    children
        .into_iter()
        .map(|(h, child)| {
            let out = child.and_then(|c| finish_by(c, deadline));
            (h, out)
        })
        .collect()
}

/// The remote command that delivers the message there, every argument quoted.
pub(crate) fn remote_msg_command(target: &str, text: &str, sender: &str, wire: &super::steer::wire::Wire, as_json: bool) -> String {
    let q = crate::wt::shq;
    let wire: String = wire.args().iter().map(|a| format!(" {}", q(a))).collect();
    format!(
        "{REMOTE_PATH} {NO_MESH_ENV}=1 workspan agent msg {}{} --from {}{wire} -- {}",
        q(target),
        if as_json { " --json" } else { "" },
        q(sender),
        q(text)
    )
}

/// Exit code of a relayed `workspan agent msg` that found no live agent for the target there, so
/// nothing was typed: the sender may look for it elsewhere without risking a second copy.
pub(crate) const NOT_LIVE_EXIT: i32 = 3;

/// Exit code of a command-line usage error: an unknown flag.
const USAGE_EXIT: i32 = 2;

/// Exit code of a shell that could not find the command: no workspan on that machine.
pub(crate) const NOT_FOUND: i32 = 127;

/// Hand the message to `host`'s own `workspan agent msg`, in one ssh: that machine finds the pane,
/// pastes, submits and confirms locally, with no round trip per key. Its exit code.
pub(crate) fn send_to(host: &str, target: &str, text: &str, sender: &str, wire: &super::steer::wire::Wire, as_json: bool) -> i32 {
    let run = |wire: &super::steer::wire::Wire| {
        ssh(host, &remote_msg_command(target, text, sender, wire, as_json))
            .stdin(Stdio::null())
            .status()
            .ok()
            .and_then(|s| s.code())
            .unwrap_or(1)
    };
    let mut code = run(wire);
    // A workspan there older than message ids refuses the flags as a usage error (exit 2) before
    // anything is typed: send it the plain message.
    if code == USAGE_EXIT && !wire.args().is_empty() {
        code = run(&super::steer::wire::Wire::default());
    }
    if !as_json && code != NOT_FOUND {
        eprintln!("workspan agent msg: relayed to {host}");
    }
    code
}

/// Find the one tunnel host with `target` live and deliver the message through its own bn.
/// `None` when relaying is off here (this call was itself relayed) or there are no tunnel hosts.
pub(crate) fn relay(target: &str, text: &str, sender: &str, wire: &super::steer::wire::Wire, as_json: bool) -> Option<Relay> {
    if std::env::var_os(NO_MESH_ENV).is_some() {
        return None;
    }
    let hosts = tunnel_hosts();
    if hosts.is_empty() {
        return None;
    }
    // The directory first: a fresh entry names the machine without asking any. A target that is
    // not there after all (moved, exited) is refused before anything is typed, and then every
    // machine is asked, which also refreshes the directory.
    if let Some(dir) = directory::load_fresh(&hosts) {
        if let [host] = dir.hosts_with(target).as_slice() {
            match send_to(host, target, text, sender, wire, as_json) {
                NOT_LIVE_EXIT => {}
                code => return Some(Relay::Sent { code }),
            }
        }
    }
    let dir = directory::sync(&hosts);
    let found = dir.hosts_with(target);
    let unreachable: Vec<String> = dir
        .entries
        .iter()
        .filter(|e| !e.reachable)
        .map(|e| e.host.clone())
        .collect();
    match found.as_slice() {
        [] => Some(Relay::NotFound {
            searched: hosts
                .into_iter()
                .filter(|h| !unreachable.contains(h))
                .collect(),
            unreachable,
        }),
        [host] => Some(Relay::Sent {
            code: send_to(host, target, text, sender, wire, as_json),
        }),
        _ => Some(Relay::Ambiguous { hosts: found }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_hosts_are_read_from_the_managed_blocks_only() {
        let cfg = "Host github.com\n  User git\n# >>> bn tunnel CPC-a >>>\nHost CPC-a\n  Port 2222\n\
                   # <<< bn tunnel CPC-a <<<\n# >>> bn tunnel CPC-b >>>\nMatch originalhost CPC-b exec \"nc\"\n\
                   Host CPC-b\n# <<< bn tunnel CPC-b <<<\n";
        assert_eq!(tunnel_hosts_in(cfg, &[]), vec!["CPC-a", "CPC-b"]);
        assert!(tunnel_hosts_in("Host x\n", &[]).is_empty());
        assert!(tunnel_hosts_in("# >>> bn tunnel -oProxyCommand=x >>>\n", &[]).is_empty());
    }

    #[test]
    fn plain_ssh_mesh_nodes_count_too_and_a_machine_is_listed_once() {
        let cfg = "# >>> bn mesh contabo >>>\nHost contabo\n# <<< bn mesh contabo <<<\n\
                   # >>> bn tunnel CPC-a >>>\nHost CPC-a\n# <<< bn tunnel CPC-a <<<\n\
                   # >>> bn mesh cpc-a >>>\nHost cpc-a\n# <<< bn mesh cpc-a <<<\n";
        assert_eq!(tunnel_hosts_in(cfg, &[]), vec!["contabo", "CPC-a"]);
        assert!(tunnel_hosts_in("# >>> bn mesh -oProxyCommand=x >>>\n", &[]).is_empty());
    }

    #[test]
    fn tailnet_machines_count_unless_the_last_sync_found_them_down() {
        let cfg = "# >>> bn mesh station >>>\nHost station\n# <<< bn mesh station <<<\n\
                   # >>> bn tailnet station >>>\nHost station\n# <<< bn tailnet station <<<\n\
                   # >>> bn tailnet mac >>>\nHost mac\n# <<< bn tailnet mac <<<\n\
                   # >>> bn tailnet box >>>\nHost box\n# <<< bn tailnet box <<<\n";
        assert_eq!(tunnel_hosts_in(cfg, &[]), vec!["station", "mac", "box"]);
        let down = vec!["station".to_string(), "mac".to_string()];
        assert_eq!(
            tunnel_hosts_in(cfg, &down),
            vec!["station", "box"],
            "station still has its mesh block"
        );
    }

    #[test]
    fn the_remote_path_finds_every_bn_install_and_homebrew_tmux() {
        for dir in [
            "$HOME/.bn/bin",
            "$HOME/.bin",
            "$HOME/.local/bin",
            "/opt/homebrew/bin",
        ] {
            assert!(
                REMOTE_PATH.contains(dir),
                "{dir} missing from {REMOTE_PATH}"
            );
        }
    }

    #[test]
    fn only_a_live_window_for_the_exact_target_counts() {
        let live_in = |env: &str, target: &str| {
            serde_json::from_str::<serde_json::Value>(env).is_ok_and(|v| {
                v["data"]["agents"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|r| agent_matches(r, target)))
            })
        };
        let env = r#"{"v":1,"ok":true,"data":{"agents":[
            {"target":"bn:main","has_window":true},
            {"target":"bn:done","has_window":false}]}}"#;
        assert!(live_in(env, "bn:main"));
        assert!(!live_in(env, "bn:done"));
        assert!(!live_in(env, "bn:mai"));
        assert!(!live_in("not json", "bn:main"));
        let joined = r#"{"data":{"agents":[{"repo":"bn","branch":"feat-x","target":"bn-edit:home","has_window":true}]}}"#;
        assert!(
            live_in(joined, "bn:feat-x"),
            "a window joined under another name still counts"
        );
    }

    #[test]
    fn the_relayed_command_quotes_everything_and_stops_further_relays() {
        let wire = super::super::steer::wire::Wire { id: Some("m1-2".into()), ask: true, reply_to: None };
        let cmd = remote_msg_command("bn:feat-a", "it's done; see $PR", "bn:coord", &wire, true);
        assert!(
            cmd.contains("BN_MSG_NO_MESH=1 workspan agent msg 'bn:feat-a' --json --from 'bn:coord' '--id' 'm1-2' '--ask' -- "),
            "{cmd}"
        );
        assert!(cmd.ends_with(&crate::wt::shq("it's done; see $PR")));
        let plain = remote_msg_command("bn:feat-a", "-starts with a dash", "bn:coord", &Default::default(), false);
        assert!(plain.ends_with("--from 'bn:coord' -- '-starts with a dash'"), "{plain}");
    }
}
