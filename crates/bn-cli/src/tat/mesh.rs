use crate::cmd::agent::mesh::tunnel_hosts_in;
use std::time::Duration;

pub(super) fn connected_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let status = std::path::Path::new(&home).join(".cache/bn/tunnels.status");
    // Match the status bar's watchdog freshness policy without blocking the picker on SSH.
    let fresh = std::fs::metadata(&status)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(600));
    if !fresh {
        return Vec::new();
    }
    let status = std::fs::read_to_string(status).unwrap_or_default();
    let config =
        std::fs::read_to_string(crate::connect::ssh_dir().join("config")).unwrap_or_default();
    let mut hosts = tunnel_hosts_in(&config, &[]);
    hosts.retain(|host| {
        status.lines().any(|line| {
            let mut fields = line.split_whitespace();
            fields
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(host))
                && fields.next() == Some("ok")
        })
    });
    hosts.sort();
    hosts
}
