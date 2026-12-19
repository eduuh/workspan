use bn_core::resolver::Config;
use bn_core::worker::transport::{RealSshRunner, SshRun, SshRunner};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use crate::cmd::agent::{mesh::REMOTE_PATH, safe_ssh_host};

fn cache(name: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".cache/bn")
        .join(name)
}

fn local_alias(cfg: &Config) -> String {
    let home = dirs::home_dir().unwrap_or_default();
    let tunnel = std::env::var_os("BN_TUNNEL_CONF")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config/bn/tunnel.conf"));
    let hostname = cfg.machine().split('.').next().unwrap_or(cfg.machine());
    let shared = cfg.work_root.join("tunnel.conf");
    let shared_key = format!("machine.{hostname}.nick");
    let nickname = |file: &std::path::Path, key: &str| {
        crate::git::git_capture(
            &["config", "--file", file.to_str()?, "--get", key],
            None,
            true,
        )
        .filter(|nick| nick.len() <= 20 && safe_ssh_host(nick))
    };
    nickname(&tunnel, "bn.tunnelNick")
        .or_else(|| nickname(&shared, &shared_key))
        .or_else(|| {
            crate::git::git_capture(
                &["config", "--global", "--get", "bn.tunnelNick"],
                None,
                true,
            )
            .filter(|nick| nick.len() <= 20 && safe_ssh_host(nick))
        })
        .unwrap_or_else(|| hostname.to_owned())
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
struct Node {
    target: String,
    back: String,
}

fn nodes() -> BTreeMap<String, Node> {
    let path = std::env::var_os("BN_MESH_CONF")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".config/bn/mesh.conf")
        });
    let mut nodes = BTreeMap::<String, Node>::new();
    let Ok(output) = crate::git::git_command(&["config", "--file"])
        .arg(path)
        .args(["--get-regexp", r"^mesh\..*\.(target|back)$"])
        .output()
    else {
        return nodes;
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some((name, field)) = key.strip_prefix("mesh.").and_then(|s| s.rsplit_once('.')) else {
            continue;
        };
        if !safe_ssh_host(name) {
            continue;
        }
        let node = nodes.entry(name.to_owned()).or_default();
        match field {
            "target" => node.target = value.to_owned(),
            "back" => node.back = value.to_owned(),
            _ => {}
        }
    }
    nodes.retain(|_, node| !node.target.is_empty());
    nodes
}

fn probe(name: &str, command: &str) -> Option<String> {
    let args = [
        "-oBatchMode=yes",
        "-oConnectTimeout=8",
        "-oClearAllForwardings=yes",
        "--",
        name,
        command,
    ];
    let argv = args.map(str::to_string);
    match RealSshRunner.run(&argv, None, Duration::from_secs(20)) {
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => Some(stdout),
        _ => None,
    }
}

fn line(name: &str, node: &Node, me: &str, windows: &str) -> String {
    let online = probe(name, "true").is_some();
    let mut version = None;
    let mut agents = None;
    let mut back = if node.back == "none" { "off" } else { "-" };
    if online {
        version = probe(name, &format!("{REMOTE_PATH} workspan --version"))
            .and_then(|s| s.split_whitespace().nth(1).map(str::to_owned));
        agents = probe(name, &format!("{REMOTE_PATH} workspan agent live --json"))
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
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
                    "ssh -oBatchMode=yes -oConnectTimeout=6 -oClearAllForwardings=yes -- {me} true"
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
    let nodes = nodes();
    let tailnet = std::fs::read_to_string(cache("tailnet.status")).unwrap_or_default();
    if nodes.is_empty() && tailnet.is_empty() {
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
