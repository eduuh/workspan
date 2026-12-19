use bn_core::resolver::Config;
use bn_core::worker::transport::{RealSshRunner, SshRun, SshRunner};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::settings;
use crate::cmd::agent::{mesh::REMOTE_PATH, safe_ssh_host};

pub(super) fn cache(name: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".cache/bn")
        .join(name)
}

pub(super) fn nickname(cfg: &Config) -> Option<String> {
    let tunnel = settings::path("BN_TUNNEL_CONF", "tunnel.conf");
    let hostname = cfg.machine().split('.').next().unwrap_or(cfg.machine());
    let shared = cfg.work_root.join("tunnel.conf");
    let shared_key = format!("machine.{hostname}.nick");
    let nickname = |file: &std::path::Path, key: &str| {
        crate::git::git_capture(
            &["config", "--file", file.to_str()?, "--get", key],
            None,
            true,
        )
    };
    nickname(&tunnel, "bn.tunnelNick")
        .or_else(|| nickname(&shared, &shared_key))
        .or_else(|| {
            crate::git::git_capture(
                &["config", "--global", "--get", "bn.tunnelNick"],
                None,
                true,
            )
        })
        .filter(|nick| settings::valid_name(nick, 20))
}

pub(super) fn local_alias(cfg: &Config) -> String {
    nickname(cfg)
        .unwrap_or_else(|| {
            cfg.machine()
                .split('.')
                .next()
                .unwrap_or_default()
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        })
        .to_ascii_lowercase()
}

pub(crate) fn tunnel_status() -> Option<(bool, String)> {
    let path = cache("tunnels.status");
    let fresh = path
        .metadata()
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .is_ok_and(|age| age < Duration::from_secs(600));
    Some((fresh, std::fs::read_to_string(path).ok()?))
}

pub(crate) fn segment() -> String {
    let Some((fresh, status)) = tunnel_status() else {
        return String::new();
    };
    let (dim, green, blue) = if std::env::var("BN_TMUX_THEME").as_deref() == Ok("light") {
        ("#8990b3", "#587539", "#2e7de9")
    } else {
        ("#565f89", "#9ece6a", "#7aa2f7")
    };
    if !fresh {
        return format!("#[fg={dim}]⇄ ? ");
    }
    let config =
        std::fs::read_to_string(crate::connect::ssh_dir().join("config")).unwrap_or_default();
    let mut nicknames = HashMap::new();
    let mut tunnel = false;
    for line in config.lines() {
        if line.starts_with("# >>> bn tunnel ") {
            tunnel = true;
        }
        if line.starts_with("# <<< bn tunnel ") {
            tunnel = false;
        }
        let mut fields = line.split_whitespace();
        if tunnel && fields.next() == Some("Host") {
            if let (Some(host), Some(nick)) = (fields.next(), fields.next()) {
                if safe_ssh_host(nick) {
                    nicknames.insert(host, nick);
                }
            }
        }
    }
    let mut seen = HashSet::new();
    let mut out = String::new();
    for line in status.lines() {
        let mut fields = line.split_whitespace();
        let Some(host) = fields.next() else { continue };
        if fields.next() != Some("ok") || !safe_ssh_host(host) || !seen.insert(host) {
            continue;
        }
        let short = nicknames
            .get(host)
            .copied()
            .unwrap_or_else(|| host.rsplit('-').next().unwrap_or(host));
        out.push_str(&format!(" #[fg={green}]{short}✓"));
    }
    if out.is_empty() {
        out
    } else {
        format!("#[fg={blue}]⇄{out} ")
    }
}

#[derive(Default)]
pub(super) struct Node {
    pub target: String,
    pub back: String,
    pub alias: String,
    pub local: Option<u16>,
    pub remote: Option<u16>,
}

pub(super) fn conf() -> PathBuf {
    settings::path("BN_MESH_CONF", "mesh.conf")
}

pub(super) fn nodes(path: &Path) -> io::Result<BTreeMap<String, Node>> {
    let mut nodes = BTreeMap::<String, Node>::new();
    for (key, value) in settings::values(path)? {
        let Some((name, field)) = key.strip_prefix("mesh.").and_then(|s| s.rsplit_once('.')) else {
            continue;
        };
        if !settings::valid_name(name, 32) {
            continue;
        }
        let node = nodes.entry(name.to_owned()).or_default();
        match field {
            "target" => node.target = value,
            "back" => node.back = value,
            "alias" => node.alias = value,
            "lport" => node.local = value.parse().ok().filter(|p| *p != 0),
            "rport" => node.remote = value.parse().ok().filter(|p| *p != 0),
            _ => {}
        }
    }
    nodes.retain(|_, node| !node.target.is_empty());
    Ok(nodes)
}

pub(super) fn ssh_args(path: Option<&Path>) -> Vec<String> {
    let mut args = vec![];
    if let Some(path) = path {
        args.extend(["-F".into(), path.to_string_lossy().into_owned()]);
    } else if std::env::var_os("BN_SSH_DIR").is_some() {
        args.extend([
            "-F".into(),
            crate::connect::ssh_dir()
                .join("config")
                .to_string_lossy()
                .into_owned(),
        ]);
    }
    args.extend(
        [
            "-T",
            "-oBatchMode=yes",
            "-oConnectTimeout=8",
            "-oForwardAgent=no",
            "-oForwardX11=no",
            "-oControlPath=none",
            "-oStrictHostKeyChecking=yes",
            "-oClearAllForwardings=yes",
        ]
        .map(String::from),
    );
    args
}

fn probe_result(name: &str, command: &str) -> SshRun {
    let mut argv = ssh_args(None);
    argv.extend(["--", name, command].map(String::from));
    RealSshRunner.run(&argv, None, Duration::from_secs(20))
}

pub(super) fn probe(name: &str, command: &str) -> Option<String> {
    match probe_result(name, command) {
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => Some(stdout),
        _ => None,
    }
}

fn line(name: &str, node: &Node, me: &str, windows: &str) -> String {
    let snapshot = crate::cmd::agent::mesh::directory::remote_command();
    let (online, reply) = match probe_result(name, &snapshot) {
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => (true, serde_json::from_str::<Value>(&stdout).ok()),
        // SSH reached the host but its Workspan is missing or incompatible.
        SshRun::Spawned {
            status: Some(code), ..
        } if code != 255 => (true, None),
        _ => (false, None),
    };
    let mut version = None;
    let mut agents = None;
    let mut back = if node.back == "none" { "off" } else { "-" };
    if online {
        version = reply
            .as_ref()
            .and_then(|v| v.pointer("/data/version")?.as_str())
            .map(str::to_owned)
            .or_else(|| {
                probe(name, &format!("{REMOTE_PATH} workspan --version"))
                    .and_then(|s| s.split_whitespace().nth(1).map(str::to_owned))
            });
        agents = reply.and_then(|v| {
            v.pointer("/data/agents")
                .or_else(|| v.get("agents"))
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter(|r| r["has_window"] == true)
                        .count()
                        .to_string()
                })
        });
        if node.back != "none" && safe_ssh_host(me) {
            back = if probe(
                name,
                &format!(
                    "ssh -oBatchMode=yes -oConnectTimeout=6 -oStrictHostKeyChecking=yes -oClearAllForwardings=yes -- {me} true"
                ),
            )
            .is_some()
            {
                "ok"
            } else {
                "down"
            };
        }
    }
    let window = if node.back == "reverse" {
        windows
            .lines()
            .find(|win| win.ends_with(&format!(":mesh-{name}")))
            .unwrap_or("(no window)")
    } else {
        ""
    };
    format!(
        "  {name:<16} {:<28} to:{:<5} back:{back:<5} bn:{:<8} agents:{:<3} {window}",
        node.target,
        if online { "ok" } else { "down" },
        version.as_deref().unwrap_or("-"),
        agents.as_deref().unwrap_or("-")
    )
}

pub(super) fn status(cfg: &Config) -> i32 {
    let nodes = match nodes(&conf()) {
        Ok(nodes) => nodes,
        Err(e) => {
            eprintln!("mesh: {e}");
            return 1;
        }
    };
    let tailnet = std::fs::read_to_string(cache("tailnet.status")).unwrap_or_default();
    if nodes.is_empty() && tailnet.is_empty() {
        let config =
            std::fs::read_to_string(crate::connect::ssh_dir().join("config")).unwrap_or_default();
        if !super::tunnels::managed_names(&config).is_empty() {
            super::emit_tunnels(cfg, false);
            return 0;
        }
        println!("mesh: no mesh nodes yet. Put your machines on one tailnet, or join one: workspan machine join <name> <user@host[:port]>");
        return 0;
    }
    let me = local_alias(cfg);
    println!("mesh: {me}");
    if !nodes.is_empty() {
        let windows = bn_core::tmux::tmux_raw(&[
            "list-windows",
            "-a",
            "-F",
            "#{session_name}:#{window_name}",
        ])
        .unwrap_or_default();
        std::thread::scope(|scope| {
            let results: Vec<_> = nodes
                .iter()
                .map(|(name, node)| scope.spawn(|| line(name, node, &me, &windows)))
                .collect();
            for result in results {
                if let Ok(row) = result.join() {
                    println!("{row}");
                }
            }
        });
    }
    let mut down = false;
    for row in tailnet.lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        if let [name, state, _, dns, ..] = fields.as_slice() {
            println!("  {name:<16} {dns:<28} tailnet:{state}");
            down |= *state != "ok";
        }
    }
    if down {
        println!("  (why a machine is not ok: workspan machine tailnet)");
    }
    0
}
