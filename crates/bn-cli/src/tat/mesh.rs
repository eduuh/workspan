use crate::cmd::agent::mesh::tunnel_hosts_in;
use std::collections::BTreeMap;
use std::time::Duration;

pub(crate) fn hosts() -> BTreeMap<String, &'static str> {
    let config =
        std::fs::read_to_string(crate::connect::ssh_dir().join("config")).unwrap_or_default();
    let mut hosts: BTreeMap<_, _> = tunnel_hosts_in(&config, &[])
        .into_iter()
        .map(|host| (host, "unknown"))
        .collect();
    let Some(home) = dirs::home_dir() else {
        return hosts;
    };
    let status = home.join(".cache/bn/tunnels.status");
    let age = std::fs::metadata(&status)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok());
    let Ok(status) = std::fs::read_to_string(status) else {
        return hosts;
    };
    for line in status.lines() {
        let mut fields = line.split_whitespace();
        let (Some(name), Some(state)) = (fields.next(), fields.next()) else {
            continue;
        };
        if let Some((_, value)) = hosts.iter_mut().find(|(h, _)| name.eq_ignore_ascii_case(h)) {
            *value = match state {
                _ if age.is_none_or(|age| age >= Duration::from_secs(600)) => "stale",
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
}

pub(super) fn actions(cfg: &bn_core::resolver::Config, row: &str) {
    let Some(host) = row.strip_prefix("mesh:") else {
        return;
    };
    if !hosts().contains_key(host) {
        return;
    }
    let mut choices = vec![("refresh".into(), "Check this machine now".into())];
    #[cfg(unix)]
    choices.extend(crate::cmd::ports::actions(host));
    let Some(action) = super::commands::pick_one(&choices, host) else {
        return;
    };
    if action == "refresh" {
        crate::connect::refresh(cfg, host);
    } else {
        #[cfg(unix)]
        crate::cmd::ports::pick(cfg, host, &action);
    }
    crate::picker::hold();
}
