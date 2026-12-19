//! `workspan machine tailnet [--sync]`: your Tailscale devices as mesh machines.
//!
//! `--sync` (run by the tunnel watchdog every pass) writes one `# >>> bn tailnet <name> >>>` block
//! per mesh machine into `~/.ssh/config`, pins trust to the host keys Tailscale SSH publishes
//! (`~/.ssh/bn_tailnet_known_hosts`), then asks each online machine for `workspan --version` and
//! records the answer in `~/.cache/bn/tailnet.status`. Everything that reads ssh config (`ssh
//! <name>`, git, `agent msg`, `connect`) then reaches the machine over the tailnet. Without
//! `--sync` it shows the machines and their last recorded state, and touches nothing.

use super::machine::settings;
use crate::*;
use bn_core::tailnet::{self, Peer, Tailnet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long one machine gets to answer the probe: a `check` ACL waits for a browser login, and
/// would otherwise hold the watchdog's pass.
const PROBE_DEADLINE: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, serde::Serialize)]
struct Row {
    name: String,
    dns: String,
    user: String,
    online: bool,
    /// ok | offline | nossh | nobn | check | down
    state: String,
    version: Option<String>,
    why: Option<String>,
}

fn read_tailnet() -> Option<Tailnet> {
    let out = Command::new("tailscale")
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    tailnet::parse_status(&String::from_utf8_lossy(&out.stdout))
}

fn status_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".cache/bn/tailnet.status")
}

/// A login name safe to write after `User` in ssh config.
fn plain_user(u: &str) -> bool {
    !u.is_empty()
        && !u.starts_with('-')
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The user a `workspan machine join` recorded for `name` (`user@host[:port]` in mesh.conf).
fn joined_user(name: &str) -> Option<String> {
    let conf = std::env::var("BN_MESH_CONF")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".config/bn/mesh.conf")
        });
    let out = Command::new("git")
        .args(["config", "--file"])
        .arg(conf)
        .args(["--get", &format!("mesh.{name}.target")])
        .output()
        .ok()?;
    let target = String::from_utf8_lossy(&out.stdout).trim().to_string();
    target.split_once('@').map(|(u, _)| u.to_string())
}

/// Who to log in as on `name`: `[hosts.<name>] user`, then the user a `machine join` recorded,
/// then the user the last sync wrote into its block, then this machine's own user. The block
/// matters once a join is retired: its user would otherwise be lost, and the next sync would
/// rewrite a working route with this machine's user name.
fn login_user(cfg: &Config, name: &str) -> String {
    let written = || {
        let config = std::fs::read_to_string(crate::connect::ssh_dir().join("config")).ok()?;
        tailnet::block_user(&config, name)
    };
    cfg.hosts
        .get(name)
        .and_then(|h| h.user.clone())
        .or_else(|| joined_user(name))
        .or_else(written)
        .or_else(|| std::env::var("USER").ok())
        .filter(|u| plain_user(u))
        .unwrap_or_else(|| "root".to_string())
}

/// The probe: `workspan --version` on the peer, over the tailnet route alone (its MagicDNS name and
/// the pinned keys), so an older `bn mesh`/`bn tunnel` block for the same name cannot answer for it.
fn spawn_probe(peer: &Peer, user: &str, known_hosts: &Path) -> Option<Child> {
    let dest = format!("{user}@{}", peer.dns);
    crate::cmd::agent::trace_ssh(&dest);
    Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=8",
            "-o",
            "StrictHostKeyChecking=yes",
        ])
        .arg("-o")
        .arg(format!("UserKnownHostsFile={}", known_hosts.display()))
        .args([
            "-o",
            "ControlMaster=auto",
            "-o",
            "ControlPath=~/.ssh/cm-%C",
            "-o",
            "ControlPersist=10m",
        ])
        .arg(dest)
        .arg(format!(
            "{} workspan --version",
            crate::cmd::agent::mesh::REMOTE_PATH
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()
}

/// Exit code (`None` when killed at the deadline), stdout and stderr.
fn finish(mut child: Child, deadline: Instant) -> (Option<i32>, String, String) {
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut out);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_string(&mut err);
    }
    (code, out, err)
}

/// What a probe's result means. Pure.
fn classify(code: Option<i32>, stdout: &str, stderr: &str) -> (&'static str, Option<String>) {
    let last = |s: &str| {
        s.lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|l| l.trim().to_string())
    };
    if stderr.contains("additional check") {
        return ("check", Some("the tailnet ACL asks for a login (action \"check\"); use \"accept\" for your own devices".into()));
    }
    match code {
        Some(0) if !stdout.trim().is_empty() => ("ok", last(stdout)),
        Some(127) => ("nobn", Some("workspan is not installed there".into())),
        None => (
            "down",
            Some(format!("no answer in {}s", PROBE_DEADLINE.as_secs())),
        ),
        _ => {
            let why = last(stderr).unwrap_or_else(|| format!("ssh exited {}", code.unwrap_or(-1)));
            let wrong_user = // Tailscale SSH closes the connection on a login user that does not exist there.
            ["Permission denied", "look up", "unknown user", "no such user", "Connection closed by"]
                .iter()
                .any(|m| stderr.contains(m));
            let hint = if wrong_user {
                "; if the login user is wrong there, set [hosts.<name>] user in config.toml"
            } else {
                ""
            };
            ("down", Some(format!("{why}{hint}")))
        }
    }
}

/// Write the known_hosts file and the managed blocks; drop blocks for machines that left.
fn write_ssh_config(cfg: &Config, candidates: &[&Peer]) -> std::io::Result<PathBuf> {
    let dir = crate::connect::ssh_dir();
    let _lock = settings::lock(&dir)?;
    let known = dir.join(tailnet::KNOWN_HOSTS_FILE);
    let path = dir.join("config");
    let old = settings::read(&path)?;
    settings::validate_blocks(&old, "tailnet")?;
    let mut new = old.clone();
    for gone in tailnet::managed_names(&old)
        .iter()
        .filter(|n| !candidates.iter().any(|p| &p.name == *n))
    {
        new = tailnet::remove_block(&new, gone);
    }
    for peer in candidates {
        new = tailnet::upsert_block(
            &new,
            &peer.name,
            &tailnet::ssh_block(peer, &login_user(cfg, &peer.name)),
        );
    }
    settings::write(&known, &tailnet::known_hosts_lines(candidates))?;
    if new != old {
        settings::write(&path, &new)?;
    }
    Ok(known)
}

fn probe_all(cfg: &Config, candidates: &[&Peer], known: &Path) -> Vec<Row> {
    let deadline = Instant::now() + PROBE_DEADLINE;
    // Every probe is spawned before the first is waited on, so the machines answer at once.
    #[allow(clippy::needless_collect)]
    let spawned: Vec<(Row, Option<Child>)> = candidates
        .iter()
        .map(|p| {
            let user = login_user(cfg, &p.name);
            let child = (p.online && !p.host_keys.is_empty())
                .then(|| spawn_probe(p, &user, known))
                .flatten();
            (row(p, user), child)
        })
        .collect();
    spawned
        .into_iter()
        .map(|(mut row, child)| {
            let (state, why) = match child {
                _ if !row.online => ("offline", None),
                None => (
                    "nossh",
                    Some(
                        "no Tailscale SSH host keys published; run `tailscale set --ssh` there"
                            .into(),
                    ),
                ),
                Some(c) => {
                    let (code, out, err) = finish(c, deadline);
                    classify(code, &out, &err)
                }
            };
            row.state = state.to_string();
            if state == "ok" {
                row.version = why;
            } else {
                row.why = why;
            }
            row
        })
        .collect()
}

fn row(p: &Peer, user: String) -> Row {
    Row {
        name: p.name.clone(),
        dns: p.dns.clone(),
        user,
        online: p.online,
        state: "unknown".into(),
        version: None,
        why: None,
    }
}

/// `<name> <state> <ts> <dns>` per machine: what the watchdog and the status bar read.
fn write_status(rows: &[Row]) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let body: String = rows
        .iter()
        .map(|r| format!("{} {} {now} {}\n", r.name, r.state, r.dns))
        .collect();
    let _ = settings::write(&status_path(), &body);
}

/// The states the last sync recorded, by machine name.
fn last_states() -> std::collections::HashMap<String, String> {
    std::fs::read_to_string(status_path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.to_string(), it.next()?.to_string()))
        })
        .collect()
}

/// Machines the last sync could not reach (offline, no Tailscale SSH, a `check` ACL, down): a
/// message relay skips them instead of waiting out their connect timeout. `nobn` stays, since
/// the machine is up and its error names the fix.
pub(crate) fn unreachable() -> Vec<String> {
    last_states()
        .into_iter()
        .filter(|(_, state)| !matches!(state.as_str(), "ok" | "nobn"))
        .map(|(name, _)| name)
        .collect()
}

pub(crate) fn emit_tailnet(cfg: &Config, sync: bool, json: bool) {
    let Some(net) = read_tailnet() else {
        if json {
            println!(
                "{}",
                Envelope::success(
                    "machine-tailnet",
                    serde_json::json!({ "running": false, "machines": [] })
                )
                .to_json()
            );
        } else {
            println!("tailnet: Tailscale is not running here (tailscale status), so no mesh machines come from it");
        }
        return;
    };
    let candidates = net.mesh_candidates();
    let rows = if sync {
        let known = match write_ssh_config(cfg, &candidates) {
            Ok(k) => k,
            Err(e) => {
                eprintln!("workspan machine tailnet: could not write ssh config: {e}");
                std::process::exit(1);
            }
        };
        let rows = probe_all(cfg, &candidates, &known);
        write_status(&rows);
        rows
    } else {
        let last = last_states();
        candidates
            .iter()
            .map(|p| {
                let mut r = row(p, login_user(cfg, &p.name));
                r.state = last
                    .get(&p.name)
                    .cloned()
                    .unwrap_or_else(|| "unsynced".into());
                r
            })
            .collect()
    };
    if json {
        let data = serde_json::json!({ "running": true, "me": net.me.name, "dns": net.me.dns, "machines": rows });
        println!("{}", Envelope::success("machine-tailnet", data).to_json());
        return;
    }
    println!("tailnet: {} ({})", net.me.name, net.me.dns);
    if rows.is_empty() {
        println!("  no other linux or macOS device of yours is on this tailnet");
    }
    for r in &rows {
        let detail = r.version.as_deref().or(r.why.as_deref()).unwrap_or("");
        println!(
            "  {:<18} {:<40} {:<8} {detail}",
            r.name,
            format!("{}@{}", r.user, r.dns),
            r.state
        );
    }
    if !sync {
        println!("  (last sync; `workspan machine tailnet --sync` writes ssh config and checks each machine)");
    }
}

/// Why `peer` cannot take a file now, or `None` when it can. Pure.
fn send_refusal(peer: &Peer) -> Option<String> {
    if !peer.online {
        return Some(format!(
            "{} is offline; Taildrop needs it online",
            peer.name
        ));
    }
    // Tailscale's own verdict: 1 is "available"; anything else is its reason code.
    (peer.taildrop != 1).then(|| {
        format!(
            "Tailscale says {} cannot receive files now (Taildrop status {})",
            peer.name, peer.taildrop
        )
    })
}

/// `workspan machine send <file>... <device>`: Taildrop the files to one of your devices. Its exit code.
pub(crate) fn send(args: &[String]) -> i32 {
    let Some((device, files)) = args.split_last() else {
        return 2;
    };
    if let Some(missing) = files.iter().find(|f| !Path::new(f).is_file()) {
        eprintln!("workspan machine send: {missing} is not a file");
        return 2;
    }
    let Some(net) = read_tailnet() else {
        eprintln!("workspan machine send: Tailscale is not running here (tailscale status)");
        return 1;
    };
    let Some(peer) = net.find(device) else {
        eprintln!("workspan machine send: no device of yours named {device} on this tailnet (tailscale file cp --targets lists them)");
        return 1;
    };
    if let Some(why) = send_refusal(peer) {
        eprintln!("workspan machine send: {why}");
        return 1;
    }
    let target = format!("{}:", peer.dns.split('.').next().unwrap_or(&peer.name));
    let ok = Command::new("tailscale")
        .args(["file", "cp"])
        .args(files)
        .arg(&target)
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        eprintln!(
            "workspan machine send: sent {} file(s) to {}",
            files.len(),
            peer.name
        );
    }
    if ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_result_names_the_fix() {
        assert_eq!(
            classify(Some(0), "workspan 0.6.13\n", ""),
            ("ok", Some("workspan 0.6.13".into()))
        );
        assert_eq!(classify(Some(127), "", "sh: workspan: not found").0, "nobn");
        assert_eq!(classify(None, "", "").0, "down");
        let (state, why) = classify(None, "", "# Tailscale SSH requires an additional check.\n# To authenticate, visit: https://login.tailscale.com/a/x\n");
        assert_eq!(state, "check");
        assert!(why.unwrap().contains("accept"));
        assert_eq!(
            classify(Some(255), "", "Host key verification failed.\n"),
            ("down", Some("Host key verification failed.".into()))
        );
        let (_, why) = classify(
            Some(255),
            "",
            "dush@station: Permission denied (publickey).\n",
        );
        assert!(why.unwrap().contains("[hosts.<name>] user"));
        let (_, why) = classify(Some(255), "", "Connection closed by 100.64.0.1 port 22\n");
        assert!(
            why.unwrap().contains("[hosts.<name>] user"),
            "seen live: Tailscale SSH, unknown user"
        );
    }

    #[test]
    fn send_refuses_an_offline_device_or_one_tailscale_says_cannot_receive() {
        let mut p = Peer {
            name: "phone".into(),
            dns: "phone.example.ts.net".into(),
            os: "iOS".into(),
            online: true,
            tagged: false,
            user_id: 1,
            host_keys: vec![],
            taildrop: 1,
        };
        assert_eq!(send_refusal(&p), None);
        p.taildrop = 5;
        assert!(send_refusal(&p).unwrap().contains("status 5"));
        p.online = false;
        assert!(send_refusal(&p).unwrap().contains("offline"));
    }

    #[test]
    fn a_login_name_that_could_inject_into_ssh_config_is_refused() {
        assert!(plain_user("dush"));
        assert!(plain_user("first.last"));
        assert!(!plain_user("-oProxyCommand=x"));
        assert!(!plain_user("a b"));
        assert!(!plain_user("a\nHost *"));
    }
}
