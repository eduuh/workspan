//! Private SSH port mappings. Only pinned endpoints survive the local owner.
use crate::cli::machine_cmd::PortsCmd;
use crate::{fail_json, Config, Envelope};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::time::Duration;

mod owner;
mod picker;
mod relay;
mod ssh;
mod store;

pub(crate) use picker::{actions, pick, preview};

const TAG: &str = "machine-ports";
const CLI: &str = "cli";

#[derive(Debug, Serialize, Deserialize)]
struct Error {
    code: String,
    message: String,
}

type Result<T> = std::result::Result<T, Error>;

fn error(code: &str, message: impl ToString) -> Error {
    Error {
        code: code.into(),
        message: message.to_string(),
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        error("io", e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        error("invalid_data", e)
    }
}

fn loopback(ipv6: bool) -> IpAddr {
    if ipv6 {
        Ipv6Addr::LOCALHOST.into()
    } else {
        Ipv4Addr::LOCALHOST.into()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Spec {
    host: String,
    local: u16,
    remote: u16,
    reverse: bool,
    ipv6: bool,
    fixed: bool,
}

impl Spec {
    fn id(&self) -> String {
        let direction = if self.reverse { "r" } else { "l" };
        let family = if self.ipv6 { 6 } else { 4 };
        format!(
            "{}:{direction}{family}:{}:{}",
            self.host, self.local, self.remote
        )
    }

    fn local_addr(&self) -> SocketAddr {
        SocketAddr::new(loopback(self.ipv6), self.local)
    }

    fn validate(&self) -> Result<()> {
        if self.local == 0 || self.remote == 0 {
            return Err(error("invalid_port", "ports must be between 1 and 65535"));
        }
        if self.fixed && self.local != self.remote {
            return Err(error(
                "fixed_port",
                "fixed callbacks require the original port",
            ));
        }
        Ok(())
    }

    fn row(&self, state: &str) -> Row {
        Row {
            id: self.id(),
            spec: self.clone(),
            state: state.into(),
            reason: None,
            pinned: false,
            consumers: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Row {
    id: String,
    #[serde(flatten)]
    spec: Spec,
    state: String,
    reason: Option<String>,
    pinned: bool,
    consumers: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
enum Request {
    List,
    Add(Spec, String),
    Restore(Spec),
    Remove(String, String),
    Check(String),
}

fn validate_host(cfg: &Config, host: &str) -> Result<()> {
    if !crate::cmd::agent::safe_ssh_host(host)
        || !bn_core::hosts::load_interactive(&crate::connect::ssh_dir(), &cfg.hosts)
            .iter()
            .any(|h| h.alias == host)
    {
        return Err(error("unknown_host", "choose a configured SSH host alias"));
    }
    Ok(())
}

fn forward(cfg: &Config, mut spec: Spec, interactive: bool) -> Result<Row> {
    spec.validate()?;
    validate_host(cfg, &spec.host)?;
    let request = |s: &Spec| store::one(&s.host, Request::Add(s.clone(), CLI.into()));
    let mut conflict = match request(&spec) {
        Err(e) if e.code == "port_in_use" && !spec.fixed && !spec.reverse => e,
        result => return result,
    };
    let alternative = TcpListener::bind((loopback(spec.ipv6), 0))?
        .local_addr()?
        .port();
    if interactive {
        eprint!(
            "{} is busy. Use local port {alternative} instead? [y/N] ",
            spec.local
        );
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            spec.local = alternative;
            return request(&spec);
        }
    }
    conflict
        .message
        .push_str(&format!("; try --local {alternative}"));
    Err(conflict)
}

fn by_id(id: &str, request: Request) -> Result<Row> {
    let (host, _) = id
        .split_once(':')
        .ok_or_else(|| error("invalid_id", "use an ID from machine ports list"))?;
    store::one(host, request)
}

fn open(id: &str, scheme: &str, path: &str) -> Result<Row> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(error(
            "invalid_path",
            "expected an absolute application path",
        ));
    }
    let check = || by_id(id, Request::Check(id.into()));
    let row = check()?;
    if row.spec.reverse {
        return Err(error("reverse_only", "reverse listeners are on the peer"));
    }
    let url = format!("{scheme}://{}{path}", row.spec.local_addr());
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    agent
        .head(url.split('#').next().unwrap_or(&url))
        .call()
        .map_err(|_| {
            error(
                "not_ready",
                "the forwarded service did not answer over the requested protocol",
            )
        })?;
    check()?;
    if !super::plan_view::open_here(&url) {
        return Err(error("browser_failed", "could not open the local browser"));
    }
    Ok(row)
}

fn app_ports() -> BTreeSet<(String, u16)> {
    let mut declared = BTreeSet::new();
    if let (Ok(host), Ok(ports)) = (std::env::var("BN_TUNNEL_TO"), std::env::var("BN_APP_PORTS")) {
        if crate::cmd::agent::safe_ssh_host(&host) {
            for port in ports
                .split(',')
                .filter_map(|s| s.trim().parse::<u16>().ok())
                .filter(|&p| p != 0)
            {
                declared.insert((host.clone(), port));
            }
        }
    }
    // Only the fixed-port mappings declared by remote-app, never arbitrary listeners.
    let windows = bn_core::tmux::tmux_raw(&[
        "list-panes",
        "-a",
        "-f",
        "#{&&:#{m:app-*,#{window_name}},#{||:#{==:#{session_name},workspan-tunnels},#{==:#{session_name},bn-tunnels}}}",
        "-F",
        "#{window_name}\t#{pane_start_command}",
    ])
    .unwrap_or_default();
    for line in windows.lines() {
        let Some((host, command)) = line.strip_prefix("app-").and_then(|l| l.split_once('\t'))
        else {
            continue;
        };
        if !crate::cmd::agent::safe_ssh_host(host) {
            continue;
        }
        for rule in command.split(" -L ").skip(1) {
            let Some((local, remote)) = rule
                .split_whitespace()
                .next()
                .and_then(|s| s.split_once(":127.0.0.1:"))
            else {
                continue;
            };
            if let Ok(port) = local.parse::<u16>() {
                if local == remote && port > 0 {
                    declared.insert((host.into(), port));
                }
            }
        }
    }
    declared
}

fn list(host_filter: Option<&str>) -> Result<Vec<Row>> {
    let mut rows = BTreeMap::new();
    for (host, port) in app_ports() {
        let spec = Spec {
            host,
            local: port,
            remote: port,
            fixed: true,
            reverse: false,
            ipv6: false,
        };
        rows.insert(spec.id(), spec.row("declared"));
    }
    let pins = store::pins()?;
    for spec in pins.values() {
        rows.insert(spec.id(), spec.row("stopped"));
    }
    let live = match host_filter {
        Some(host) => store::cached(host)?,
        None => store::live()?,
    };
    for row in live {
        rows.insert(row.id.clone(), row);
    }
    rows.retain(|id, row| {
        row.pinned = pins.contains_key(id);
        host_filter.is_none_or(|host| host == row.spec.host)
    });
    Ok(rows.into_values().collect())
}

fn execute(cfg: &Config, action: PortsCmd, interactive: bool) -> Result<Vec<Row>> {
    let row = match action {
        PortsCmd::List => return list(None),
        PortsCmd::Forward {
            host,
            port,
            local,
            fixed,
            ipv6,
        } => {
            let fixed = fixed || app_ports().contains(&(host.clone(), port));
            forward(
                cfg,
                Spec {
                    host,
                    local: local.unwrap_or(port),
                    remote: port,
                    fixed,
                    ipv6,
                    reverse: false,
                },
                interactive && local.is_none(),
            )?
        }
        PortsCmd::Reverse {
            host,
            port,
            remote,
            ipv6,
        } => forward(
            cfg,
            Spec {
                host,
                local: port,
                remote: remote.unwrap_or(port),
                fixed: false,
                ipv6,
                reverse: true,
            },
            false,
        )?,
        PortsCmd::Stop { id } => by_id(&id, Request::Remove(id.clone(), CLI.into()))?,
        PortsCmd::Open { id, scheme, path } => open(&id, &scheme, &path)?,
        PortsCmd::Pin { id } => {
            let row = by_id(&id, Request::Check(id.clone()))?;
            if row.spec.reverse {
                return Err(error(
                    "reverse_not_pinnable",
                    "reverse forwards require a new explicit request",
                ));
            }
            store::set_pin(&id, Some(row.spec.clone()))?;
            row
        }
        PortsCmd::Unpin { id } => {
            let saved = store::set_pin(&id, None)?.ok_or_else(|| error("not_pinned", &id))?;
            by_id(&id, Request::Check(id.clone())).unwrap_or_else(|_| saved.row("stopped"))
        }
        PortsCmd::Restore { startup } => {
            let mut rows = Vec::new();
            let pins = store::pins()?;
            if startup
                && !bn_core::tmux::tmux_ok(&["set-option", "-go", "@workspan_ports_restored", "1"])
            {
                return Ok(rows);
            }
            for spec in pins.into_values() {
                let result = if startup {
                    validate_host(cfg, &spec.host)
                        .and_then(|()| store::one(&spec.host, Request::Restore(spec.clone())))
                } else {
                    forward(cfg, spec.clone(), false)
                };
                rows.push(result.unwrap_or_else(|e| {
                    let mut pending = spec.row("pending");
                    pending.reason = Some(e.code);
                    pending
                }));
            }
            return Ok(rows);
        }
        PortsCmd::Owner { host } => {
            validate_host(cfg, &host)?;
            owner::serve(&host)?;
            return Ok(Vec::new());
        }
        PortsCmd::Relay { port, ipv6 } => {
            relay::serve(port, ipv6)?;
            return Ok(Vec::new());
        }
    };
    Ok(vec![row])
}

pub(super) fn plan_view(cfg: &Config, host: &str, port: u16) -> std::result::Result<(), String> {
    use crate::event_loop::{EventLoop, LoopEvent};
    validate_host(cfg, host).map_err(|e| e.message)?;
    let mut events = EventLoop::new("plan view", vec![]);
    let consumer = format!("plan:{}", std::process::id());
    let spec = Spec {
        host: host.into(),
        local: port,
        remote: port,
        fixed: true,
        reverse: false,
        ipv6: false,
    };
    let row = store::one(host, Request::Add(spec, consumer.clone())).map_err(|e| e.message)?;
    let outcome = (|| {
        open(&row.id, "http", "/")?;
        eprintln!(
            "workspan plan view: http://{} from {host}; Ctrl-C to stop",
            row.spec.local_addr()
        );
        while events.wait(Duration::from_secs(30)) != LoopEvent::Shutdown {
            if !store::cached(host)?
                .iter()
                .any(|r| r.id == row.id && r.consumers.contains(&consumer))
            {
                return Err(error("not_active", "the port owner exited"));
            }
        }
        Ok(())
    })();
    let release = store::one(host, Request::Remove(row.id, consumer));
    outcome.and(release.map(|_| ())).map_err(|e| e.message)
}

pub(crate) fn app_mappings(host: &str, consumer: &str) -> io::Result<Vec<u16>> {
    let rows = store::cached(host).map_err(|e| io::Error::other(e.message))?;
    Ok(rows
        .into_iter()
        .filter(|r| r.state == "active" && r.consumers.contains(consumer))
        .map(|r| r.spec.local)
        .collect())
}

pub(crate) fn attach_app(host: &str, ports: &[u16], consumer: &str) -> io::Result<()> {
    let mut added = Vec::new();
    let owned = store::current(host).map_err(|e| io::Error::other(e.message))?;
    for &port in ports {
        let spec = Spec {
            host: host.into(),
            local: port,
            remote: port,
            fixed: true,
            ipv6: false,
            reverse: false,
        };
        match store::one(host, Request::Add(spec, consumer.into())) {
            Ok(row) => {
                if !owned
                    .iter()
                    .any(|r| r.id == row.id && r.consumers.contains(consumer))
                {
                    added.push(row.id);
                }
            }
            Err(e) => {
                for id in added {
                    let _ = store::one(host, Request::Remove(id, consumer.into()));
                }
                return Err(io::Error::other(format!(
                    "fixed port {port}: {}; the remote app remains running",
                    e.message
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn detach_app(host: &str, consumer: &str) -> io::Result<()> {
    let rows = store::current(host).map_err(|e| io::Error::other(e.message))?;
    for row in rows.into_iter().filter(|r| r.consumers.contains(consumer)) {
        match store::one(host, Request::Remove(row.id, consumer.into())) {
            Err(e) if !matches!(e.code.as_str(), "not_active" | "not_owned") => {
                return Err(io::Error::other(e.message))
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn run(cfg: &Config, action: Option<PortsCmd>, json: bool) {
    let action = action.unwrap_or(PortsCmd::List);
    let internal = matches!(action, PortsCmd::Owner { .. } | PortsCmd::Relay { .. });
    let mut rows = execute(cfg, action, !json && io::stdin().is_terminal())
        .unwrap_or_else(|e| fail_json(json, TAG, &e.code, &e.message));
    if internal {
        return;
    }
    let pins = store::pins().unwrap_or_else(|e| fail_json(json, TAG, &e.code, &e.message));
    for row in &mut rows {
        row.pinned = pins.contains_key(&row.id);
    }
    if json {
        println!(
            "{}",
            Envelope::success(TAG, serde_json::json!({"ports": rows})).to_json()
        );
    } else if rows.is_empty() {
        println!("No managed ports.");
    } else {
        for row in rows {
            let pin = if row.pinned { " (pinned)" } else { "" };
            let direction = if row.spec.reverse { "<-" } else { "->" };
            println!(
                "{}  {} {} {}:{}  {}{pin} {}",
                row.id,
                row.spec.local_addr(),
                direction,
                row.spec.host,
                row.spec.remote,
                row.state,
                row.reason.unwrap_or_default()
            );
        }
    }
}
