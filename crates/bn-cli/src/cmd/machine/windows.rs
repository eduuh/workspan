use super::{maintenance, mesh, tunnels};
use crate::{cmd::agent::mesh::REMOTE_PATH, Config};
use bn_core::tmux::{tmux_ok, tmux_try};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Task {
    Watch,
    Reverse {
        name: String,
        local: u16,
        remote: u16,
    },
    Sshd {
        port: u16,
        lan: bool,
    },
    Host {
        id: String,
        port: u16,
    },
    Connect {
        name: String,
        id: String,
        port: u16,
    },
}

impl Task {
    fn window(&self) -> String {
        match self {
            Self::Watch => "tunnel-watch".into(),
            Self::Reverse { name, .. } => format!("mesh-{name}"),
            Self::Sshd { .. } => "workspan-sshd".into(),
            Self::Host { .. } => "tunnel".into(),
            Self::Connect { name, .. } => format!("tunnel-{name}"),
        }
    }
}

struct Pane {
    id: String,
    pid: u32,
    task: Option<Task>,
    live: bool,
}

fn pane(window: &str) -> io::Result<Option<Pane>> {
    let format = "#{window_name}\t#{pane_id}\t#{pane_pid}\t#{pane_dead}\t#{@workspan_mesh_owner}";
    let text = match tmux_try(&["list-panes", "-a", "-F", format]) {
        Ok(text) => text,
        Err(err) if err.is_unreachable() => return Ok(None),
        Err(err) => return Err(io::Error::other(err)),
    };
    let mut found = None;
    for row in text.lines() {
        let fields: Vec<_> = row.split('\t').collect();
        let [name, id, pid, dead, tag] = fields.as_slice() else {
            continue;
        };
        let task = tag
            .strip_prefix(&format!("{id}:{pid}:"))
            .and_then(|s| serde_json::from_str::<Task>(s).ok())
            .filter(|t| t.window() == window);
        if *name != window && task.is_none() {
            continue;
        }
        if found.is_some() {
            return Err(io::Error::other(format!("ambiguous tmux window {window}")));
        }
        found = Some(Pane {
            id: id.to_string(),
            pid: pid.parse().unwrap_or_default(),
            task,
            live: *dead == "0",
        });
    }
    Ok(found)
}

pub(super) fn running(task: &Task) -> bool {
    pane(&task.window())
        .ok()
        .flatten()
        .is_some_and(|p| p.live && p.task.as_ref() == Some(task))
}

pub(super) fn hosting(port: u16) -> bool {
    pane("tunnel")
        .ok()
        .flatten()
        .is_some_and(|p| p.live && matches!(p.task,Some(Task::Host {port:p,..}) if p == port))
}

pub(super) fn lan_hosting() -> bool {
    pane("workspan-sshd")
        .ok()
        .flatten()
        .is_some_and(|p| matches!(p.task, Some(Task::Sshd { lan: true, .. })))
}

pub(super) fn listening(task: &Task, port: u16, lan: bool) -> bool {
    use netstat2::{
        get_sockets_info, AddressFamilyFlags, ProtocolFlags, ProtocolSocketInfo, TcpState,
    };
    let Some(owner) = pane(&task.window())
        .ok()
        .flatten()
        .filter(|p| p.live && p.pid > 0 && p.task.as_ref() == Some(task))
    else {
        return false;
    };
    let addr = if lan {
        std::net::Ipv4Addr::UNSPECIFIED
    } else {
        std::net::Ipv4Addr::LOCALHOST
    };
    get_sockets_info(AddressFamilyFlags::IPV4,ProtocolFlags::TCP).is_ok_and(|sockets| sockets.iter().any(|s| {
        matches!(&s.protocol_socket_info,ProtocolSocketInfo::Tcp(tcp) if tcp.state==TcpState::Listen && tcp.local_port==port && tcp.local_addr==addr)
            && s.associated_pids.contains(&owner.pid)
    }))
}

pub(super) fn stop(window: &str) -> io::Result<()> {
    if let Some(p) = pane(window)? {
        if p.task.is_none() {
            return Err(io::Error::other(format!(
                "{window}: refusing to stop an unmanaged or legacy tmux pane"
            )));
        }
        tmux_try(&["kill-pane", "-t", &p.id]).map_err(io::Error::other)?;
    }
    Ok(())
}

pub(super) fn ensure(task: Task) -> io::Result<()> {
    let window = task.window();
    if running(&task) {
        return Ok(());
    }
    stop(&window)?;
    if !tmux_ok(&["has-session", "-t", "=bn-tunnels"]) {
        let new = ["new-session", "-d", "-s", "bn-tunnels", "-n", "home"];
        if std::env::var_os("INVOCATION_ID").is_some() && !tmux_ok(&["list-sessions"]) {
            if !Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "tmux"])
                .args(new)
                .stdin(Stdio::null())
                .status()?
                .success()
            {
                return Err(io::Error::other("failed to start the tmux user scope"));
            }
        } else {
            tmux_try(&new).map_err(io::Error::other)?;
        }
    }
    let exe = std::env::current_exe()?;
    let payload = serde_json::to_string(&task)?;
    let mut args = vec![
        "new-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}:#{pane_pid}",
        "-t",
        "=bn-tunnels:",
        "-n",
        &window,
    ];
    // A persistent tmux server can predate the selected settings paths.
    let environment: Vec<_> = [
        "BN_SSH_DIR",
        "BN_TUNNEL_CONF",
        "BN_MESH_CONF",
        "BN_TUNNEL_WATCH_SECONDS",
    ]
    .into_iter()
    .filter_map(|key| std::env::var(key).ok().map(|v| format!("{key}={v}")))
    .collect();
    for assignment in &environment {
        args.extend(["-e", assignment.as_str()]);
    }
    args.extend([
        "--",
        exe.to_str()
            .ok_or_else(|| io::Error::other("invalid executable path"))?,
        "machine",
        "mesh-worker",
        &payload,
    ]);
    let owner = tmux_try(&args).map_err(io::Error::other)?;
    let (id, _) = owner
        .trim()
        .split_once(':')
        .ok_or_else(|| io::Error::other("missing tmux owner ID"))?;
    tmux_try(&[
        "set-option",
        "-p",
        "-t",
        id,
        "@workspan_mesh_owner",
        &format!("{}:{payload}", owner.trim()),
    ])
    .map_err(io::Error::other)?;
    Ok(())
}

pub(super) fn reverse(name: &str, node: &mesh::Node) -> io::Result<()> {
    let (Some(local), Some(remote)) = (node.local, node.remote) else {
        return Err(io::Error::other("missing saved reverse ports"));
    };
    ensure(Task::Reverse {
        name: name.into(),
        local,
        remote,
    })
}

pub(super) fn serve(cfg: &Config, task: &str) -> io::Result<String> {
    let task: Task = serde_json::from_str(task)?;
    let current = std::env::var("TMUX_PANE").unwrap_or_default();
    // The parent tags the new pane by ID after tmux returns it. Do not
    // start a worker if the parent disappeared between those two commands.
    if current.is_empty()
        || !(0..25).any(|_| {
            let found = pane(&task.window()).ok().flatten().is_some_and(|p| {
                p.id == current && p.pid == std::process::id() && p.task.as_ref() == Some(&task)
            });
            if !found {
                thread::sleep(Duration::from_millis(40));
            }
            found
        })
    {
        return Err(io::Error::other("mesh workers need an owned tmux pane"));
    }
    match task {
        Task::Watch => {
            let seconds = std::env::var("BN_TUNNEL_WATCH_SECONDS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(60);
            loop {
                thread::sleep(Duration::from_secs(seconds));
                crate::cmd::jobs::run_native_job(
                    cfg,
                    None,
                    "machine-maintain",
                    super::job_maintain,
                );
            }
        }
        Task::Reverse {
            name,
            local,
            remote,
        } => {
            let mut delay = 2;
            while mesh::nodes(&mesh::conf())?.get(&name).is_some_and(|n| {
                n.back == "reverse" && n.local == Some(local) && n.remote == Some(remote)
            }) {
                let started = Instant::now();
                if let Err(e) = link(&name, local, remote) {
                    eprintln!("mesh: {e}");
                }
                if started.elapsed().as_secs() >= 60 {
                    delay = 2;
                }
                thread::sleep(Duration::from_secs(delay));
                delay = (delay * 2).min(15);
            }
        }
        Task::Sshd { port, lan } => tunnels::serve_sshd(port, lan)?,
        Task::Host { id, port } => devtunnel(cfg, &id, port, true)?,
        Task::Connect { id, port, .. } => devtunnel(cfg, &id, port, false)?,
    }
    Ok(String::new())
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// TCP -R can listen publicly when a server sets GatewayPorts=yes. The same
// versioned loopback relay used for app ports owns the remote TCP bind here.
fn link(name: &str, local: u16, remote: u16) -> io::Result<()> {
    let mut args = mesh::ssh_args(None);
    args.extend(
        [
            "-oExitOnForwardFailure=yes",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=3",
            "-oControlMaster=no",
            "-oForkAfterAuthentication=no",
        ]
        .map(String::from),
    );
    let mut peer = OwnedChild(
        Command::new("ssh")
            .args(&args)
            .args(["--", name])
            .arg(format!(
                "{REMOTE_PATH} workspan machine ports relay {remote}"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let response = peer
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing relay response"))?;
    let (send, recv) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(response.take(256)).read_line(&mut line);
        let _ = send.send(line);
    });
    let response = recv
        .recv_timeout(Duration::from_secs(15))
        .unwrap_or_default();
    let token = response
        .trim()
        .strip_prefix("WORKSPAN-LOOPBACK/1 ")
        .filter(|s| s.len() == 12 && s.bytes().all(|c| c.is_ascii_alphanumeric()))
        .ok_or_else(|| {
            io::Error::other("peer needs a compatible loopback relay and a free return port")
        })?;
    args.retain(|s| s != "-oClearAllForwardings=yes");
    let config = Command::new("ssh")
        .args(&args)
        .args(["-G", "--", name])
        .stdin(Stdio::null())
        .output()?;
    if !config.status.success()
        || String::from_utf8_lossy(&config.stdout).lines().any(|l| {
            matches!(
                l.split_whitespace().next(),
                Some("localforward" | "remoteforward" | "dynamicforward")
            )
        })
    {
        return Err(io::Error::other(
            "mesh back-link needs an alias without inherited forwards",
        ));
    }
    let rule = format!("/tmp/ws-{token}/s:127.0.0.1:{local}");
    let mut forward = OwnedChild(
        Command::new("ssh")
            .args(&args)
            .args(["-N", "-R", &rule, "--", name])
            .stdin(Stdio::null())
            .spawn()?,
    );
    while peer.0.try_wait()?.is_none() && forward.0.try_wait()?.is_none() {
        thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

fn devtunnel(cfg: &Config, id: &str, port: u16, host: bool) -> io::Result<()> {
    let mode = if host { "host" } else { "connect" };
    let mut delay = 10;
    loop {
        if host && !maintenance::Preferences::load(cfg)?.host {
            return Ok(());
        }
        let dt = tunnels::Client::new();
        dt.verify_account()?;
        if dt.checked_port(id)? != port {
            return Err(io::Error::other(
                "Dev Tunnel port changed; run machine maintain",
            ));
        }
        if host {
            let lan = maintenance::Preferences::load(cfg)?.lan;
            if !listening(&Task::Sshd { port, lan }, port, lan) {
                return Err(io::Error::other("not hosting an unverified local listener"));
            }
        } else if tunnels::listening(port) {
            return Err(io::Error::other("local connection port already occupied"));
        }
        let started = Instant::now();
        let mut child = Command::new(&dt.path)
            .args([mode, id])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let rate = |pipe: Box<dyn Read + Send>| {
            thread::spawn(move || {
                let mut limited = false;
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    limited |= line.contains("(429)");
                }
                limited
            })
        };
        let stdout = child.stdout.take().map(|p| rate(Box::new(p)));
        let stderr = child.stderr.take().map(|p| rate(Box::new(p)));
        if host {
            let lan = maintenance::Preferences::load(cfg)?.lan;
            while child.try_wait()?.is_none() {
                if !listening(&Task::Sshd { port, lan }, port, lan) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io::Error::other(
                        "owned SSH listener disappeared; stopped hosting",
                    ));
                }
                thread::sleep(Duration::from_secs(3));
            }
        } else {
            child.wait()?;
        }
        let limited = [stdout, stderr]
            .into_iter()
            .flatten()
            .any(|t| t.join().unwrap_or(false));
        if started.elapsed().as_secs() >= 120 {
            delay = 10;
        }
        let wait = if limited { 300 } else { delay };
        let jitter = u64::from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos(),
        ) % (wait / 4 + 1);
        eprintln!("devtunnel {mode} exited; retrying in {}s", wait + jitter);
        thread::sleep(Duration::from_secs(wait + jitter));
        delay = if limited { 20 } else { (delay * 2).min(600) };
    }
}
