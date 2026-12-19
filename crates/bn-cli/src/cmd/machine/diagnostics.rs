use super::{maintenance::Preferences, mesh, settings, tunnels, windows};
use crate::{connect::ssh_dir, Config, Envelope};
use bn_core::runner::{CommandRunner, RealRunner};
use bn_core::worker::transport::{RealSshRunner, SshRun, SshRunner};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

#[derive(Serialize)]
struct Row {
    machine: String,
    state: &'static str,
    route: String,
    host_end: String,
    note: String,
}

fn report(cfg: &Config, name: &str) -> Option<String> {
    let text = crate::git::git_capture(
        &[
            "cat-file",
            "-p",
            &format!("refs/bn-status/{name}:tunnels.status"),
        ],
        Some(&cfg.work_root),
        true,
    )?;
    let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key));
    let age = bn_core::util::now_epoch_secs().checked_sub(field("at=")?.parse().ok()?)?;
    if age > 1500 {
        return Some(format!(
            "last report {}m ago; peer or watchdog may be offline",
            age / 60
        ));
    }
    if field("role=") == Some("off") {
        return Some("hosting is disabled on this machine".into());
    }
    field("reason=")
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(|s| s.chars().take(180).collect())
}

fn route(name: &str) -> String {
    let mut args = mesh::ssh_args(None);
    args.extend(["-G", "--", name].map(String::from));
    let SshRun::Spawned {
        status: Some(0),
        stdout,
        ..
    } = RealSshRunner.run(&args, None, Duration::from_secs(5))
    else {
        return "unknown".into();
    };
    let field = |key: &str| stdout.lines().find_map(|line| line.strip_prefix(key));
    let port = field("port ").unwrap_or("?");
    match field("hostname ") {
        Some("127.0.0.1") => format!("tunnel :{port}"),
        Some(ip)
            if ip
                .parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| ip.is_private()) =>
        {
            format!("LAN {ip}:{port}")
        }
        Some(host) if crate::cmd::agent::safe_ssh_host(host) => format!("SSH {host}:{port}"),
        _ => "unknown".into(),
    }
}

fn check(cfg: &Config, name: &str, host: Option<&tunnels::Host>, known: bool) -> Row {
    let nick = host.and_then(|h| h.labels.iter().find_map(|s| s.strip_prefix("bn-nick-")));
    let machine = nick.map_or_else(|| name.to_owned(), |nick| format!("{nick} ({name})"));
    let host_end = match host.and_then(|h| h.connections) {
        Some(0) => "no",
        Some(_) => "yes",
        None => "?",
    };
    let route = if known { route(name) } else { "-".into() };
    let (state, note) = if !known {
        ("new", "not configured here; run workspan machine setup")
    } else if host_end == "no" && route.starts_with("tunnel ") {
        ("DOWN", "no host connected to the relay")
    } else if mesh::probe(name, "true").is_some() {
        ("ok", "")
    } else {
        (
            "DOWN",
            "check SSH trust, login key and the local connection window",
        )
    };
    let note = if state == "ok" {
        String::new()
    } else {
        report(cfg, name).unwrap_or_else(|| note.into())
    };
    Row {
        machine,
        state,
        route,
        host_end: host_end.into(),
        note,
    }
}

fn codespaces(config: &str) -> io::Result<Vec<Row>> {
    let mut known = BTreeMap::new();
    for line in config.lines() {
        let Some(name) = line
            .strip_prefix("# >>> bn codespace ")
            .and_then(|s| s.strip_suffix(" >>>"))
            .filter(|n| settings::valid_name(n, 63))
        else {
            continue;
        };
        if let Some(cs) = settings::section(config, &format!("codespace {name}"))?
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("# bn: codespace ")))
        {
            known.insert(name, cs);
        }
    }
    if known.is_empty() {
        return Ok(Vec::new());
    }
    let listed = RealRunner
        .run_with_timeout(
            "gh",
            &["cs", "list", "--json", "name,state"],
            Duration::from_secs(15),
        )
        .ok_stdout()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default();
    Ok(known
        .into_iter()
        .map(|(name, cs)| {
            let state = listed
                .iter()
                .find(|item| item["name"] == cs)
                .and_then(|item| item["state"].as_str())
                .unwrap_or("?");
            let (status, note) = match state {
                "Available" if mesh::probe(name, "true").is_some() => ("ok", ""),
                "Available" => ("DOWN", "SSH failed"),
                "?" => ("?", "not listed or GitHub unavailable"),
                _ => ("stop", "not checked; SSH could wake this codespace"),
            };
            Row {
                machine: name.into(),
                state: status,
                route: "codespace".into(),
                host_end: state.into(),
                note: note.into(),
            }
        })
        .collect())
}

pub(super) fn emit(cfg: &Config, json: bool) -> io::Result<()> {
    let prefs = Preferences::load(cfg)?;
    let config = settings::read(&ssh_dir().join("config"))?;
    settings::validate_blocks(&config, "tunnel")?;
    let client = tunnels::Client::new();
    let mut known = tunnels::managed_names(&config)
        .into_iter()
        .map(|name| (name.to_ascii_lowercase(), (name.to_owned(), None, true)))
        .collect::<BTreeMap<_, _>>();
    let account = match client.account().and_then(|account| {
        if prefs
            .account
            .as_ref()
            .is_some_and(|prior| prior != &account)
        {
            return Err(io::Error::other(
                "different Dev Tunnels account; showing configured hosts only",
            ));
        }
        client.hosts()
    }) {
        Err(e) => e.to_string(),
        Ok(hosts) => {
            for host in hosts {
                if host.name.eq_ignore_ascii_case(&prefs.name) {
                    continue;
                }
                let entry = known
                    .entry(host.name.to_ascii_lowercase())
                    .or_insert_with(|| (host.name.clone(), None, false));
                entry.1 = Some(host);
            }
            "signed in".into()
        }
    };
    let mut rows = std::thread::scope(|scope| {
        // Start every independent probe before waiting for any SSH timeout.
        #[allow(clippy::needless_collect)]
        let checks = known
            .values()
            .map(|(name, host, known)| scope.spawn(move || check(cfg, name, host.as_ref(), *known)))
            .collect::<Vec<_>>();
        checks
            .into_iter()
            .filter_map(|result| result.join().ok())
            .collect::<Vec<_>>()
    });
    rows.extend(codespaces(&config)?);
    let hosting = if !prefs.host {
        "off".to_string()
    } else if windows::hosting(prefs.port) && tunnels::listening(prefs.port) {
        format!("hosting on port {}", prefs.port)
    } else {
        "not hosting locally".into()
    };
    let watchdog = match mesh::tunnel_status() {
        Some((true, _)) => "fresh",
        Some(_) => "stale",
        None => "no checks yet",
    };
    if json {
        println!("{}",Envelope::success("machine-tunnels",json!({"machine":prefs.name,"nickname":prefs.nick,"account":account,"hosting":hosting,"watchdog":watchdog,"machines":rows})).to_json());
    } else {
        println!(
            "tunnels: {}\n  account    {account}\n  this host  {hosting}\n  watchdog   {watchdog}",
            prefs.name
        );
        println!(
            "  {:<20} {:<5} {:<24} {:<8} NOTE",
            "MACHINE", "STATE", "ROUTE", "HOST-END"
        );
        for row in rows {
            println!(
                "  {:<20} {:<5} {:<24} {:<8} {}",
                row.machine, row.state, row.route, row.host_end, row.note
            );
        }
    }
    Ok(())
}
