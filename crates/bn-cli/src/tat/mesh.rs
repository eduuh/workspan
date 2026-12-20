use crate::cmd::agent::mesh::tunnel_hosts_in;
use std::collections::BTreeMap;

pub(crate) fn hosts() -> BTreeMap<String, &'static str> {
    let config =
        std::fs::read_to_string(crate::connect::ssh_dir().join("config")).unwrap_or_default();
    let mut hosts: BTreeMap<_, _> = tunnel_hosts_in(&config, &[])
        .into_iter()
        .map(|host| (host, "unknown"))
        .collect();
    let Some((fresh, status)) = crate::cmd::machine::mesh::tunnel_status() else {
        return hosts;
    };
    for line in status.lines() {
        let mut fields = line.split_whitespace();
        let (Some(name), Some(state)) = (fields.next(), fields.next()) else {
            continue;
        };
        if let Some((_, value)) = hosts.iter_mut().find(|(h, _)| name.eq_ignore_ascii_case(h)) {
            *value = match state {
                _ if !fresh => "stale",
                _ if *value == "online" => "online",
                "ok" => "online",
                "down" | "offline" => "offline",
                _ => "unavailable",
            };
        }
    }
    hosts
}

pub(crate) fn preview(host: &str) {
    let hosts = hosts();
    println!("Cached status: {}", hosts.get(host).unwrap_or(&"unknown"));
    #[cfg(unix)]
    for line in crate::cmd::ports::preview(host) {
        println!("  {line}");
    }
    for target in live_targets(host) {
        println!("  Agent: {target}");
    }
}

fn live_targets(host: &str) -> Vec<String> {
    let Some(dir) = crate::cmd::agent::mesh::directory::cached() else {
        return Vec::new();
    };
    dir.entries
        .into_iter()
        .filter(|entry| entry.reachable && entry.host == host)
        .flat_map(|entry| entry.agents)
        .filter_map(|agent| {
            let target = agent["target"].as_str()?;
            (target.contains(':') && crate::cmd::machine::handoff::valid_session(target))
                .then(|| target.to_owned())
        })
        .collect()
}

pub(super) fn actions(cfg: &bn_core::resolver::Config, row: &str) {
    let Some(host) = row.strip_prefix("mesh:") else {
        return;
    };
    if !hosts().contains_key(host) {
        return;
    }
    let mut choices = vec![("refresh".into(), "Check this machine now".into())];
    let targets = live_targets(host);
    choices.extend(
        targets
            .iter()
            .map(|target| (format!("agent {target}"), format!("Attach to {target}"))),
    );
    #[cfg(unix)]
    choices.extend(crate::cmd::ports::actions(host));
    let Some(action) = super::commands::pick_one(&choices, host) else {
        return;
    };
    if let Some(target) = action.strip_prefix("agent ") {
        if targets.iter().any(|t| t == target) {
            crate::connect::managed(cfg, host, Some(target), false, false);
        }
        return;
    } else if action == "refresh" {
        crate::connect::refresh(cfg, host);
    } else {
        #[cfg(unix)]
        crate::cmd::ports::pick(cfg, host, &action);
    }
    crate::picker::hold();
}
