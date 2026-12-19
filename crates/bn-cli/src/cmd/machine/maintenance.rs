use super::{
    join, mesh, prerequisites,
    report::{Reason, Report},
    settings, tunnels, windows,
};
use crate::{connect::ssh_dir, Config};
use bn_core::flock::{self, FlockOutcome, LockGuard};
use bn_core::runner::{CommandRunner, RealRunner};
use bn_core::tmux::tmux_ok;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

pub(super) mod unattended;

pub(super) fn exclusive() -> io::Result<LockGuard> {
    let file =
        flock::open_lock_file(&mesh::cache("machine-maintain.lock")).map_err(io::Error::other)?;
    match flock::try_lock(&file) {
        FlockOutcome::Acquired => Ok(LockGuard::new(file)),
        FlockOutcome::Held => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "machine maintenance in progress",
        )),
        FlockOutcome::Failed(reason) => Err(io::Error::other(reason)),
    }
}

pub(super) struct Preferences {
    pub name: String,
    pub nick: Option<String>,
    pub host: bool,
    pub lan: bool,
    pub port: u16,
    auto: bool,
    enabled: bool,
    pub reports: bool,
    pub account: Option<String>,
}

impl Preferences {
    pub(super) fn path() -> PathBuf {
        settings::path("BN_TUNNEL_CONF", "tunnel.conf")
    }

    pub(super) fn load(cfg: &Config) -> io::Result<Self> {
        let values = settings::values(&Self::path())?;
        let flag = |key: &str, default: bool| -> io::Result<bool> {
            let value = values.get(&key.to_ascii_lowercase()).cloned().or_else(|| {
                crate::git::git_capture(&["config", "--global", "--get", key], None, true)
            });
            match value.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("on" | "yes" | "true" | "1") => Ok(true),
                Some("off" | "no" | "false" | "0") => Ok(false),
                None => Ok(default),
                _ => Err(io::Error::other(format!("invalid boolean {key}"))),
            }
        };
        let name = std::env::var("BN_TUNNEL_NAME")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| values.get("bn.tunnelname").cloned())
            .unwrap_or_else(|| cfg.machine().split('.').next().unwrap_or_default().into());
        if !settings::valid_name(&name, 63) {
            return Err(io::Error::other(
                "set BN_TUNNEL_NAME to a valid short hostname",
            ));
        }
        let port = match std::env::var("BN_TUNNEL_SSH_PORT") {
            Ok(s) => s
                .parse::<u16>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| io::Error::other("invalid BN_TUNNEL_SSH_PORT"))?,
            Err(_) => tunnels::configured_port()?.unwrap_or_else(|| tunnels::port_for(&name)),
        };
        let nick = match values.get("bn.tunnelnick") {
            Some(value) if value.is_empty() => None,
            Some(value) if settings::valid_name(value, 20) => Some(value.clone()),
            Some(_) => return Err(io::Error::other("invalid tunnel nickname")),
            None => mesh::nickname(cfg),
        };
        Ok(Self {
            name,
            nick,
            port,
            host: flag("bn.tunnelHost", true)?
                && std::env::var("BN_TUNNEL_HOST").as_deref() != Ok("0"),
            lan: flag("bn.tunnelLan", false)?
                && std::env::var("BN_TUNNEL_LAN").as_deref() != Ok("0"),
            auto: flag("bn.tunnelAuto", true)?
                && std::env::var("BN_TUNNEL_AUTO").as_deref() != Ok("0"),
            enabled: flag("bn.tunnelEnabled", false)?,
            reports: flag("bn.tunnelReports", true)?
                && std::env::var("BN_TUNNEL_REPORTS").as_deref() != Ok("0"),
            account: values.get("bn.tunnelaccount").cloned(),
        })
    }

    fn preview(&self) -> String {
        format!(
            "{}: host={}, LAN={}, auto={}, notes reports={}, SSH port={}, nickname={}",
            self.name,
            self.host,
            self.lan,
            self.auto,
            self.reports,
            self.port,
            self.nick.as_deref().unwrap_or("-")
        )
    }
}

pub(super) fn setup(
    cfg: &Config,
    dry_run: bool,
    check: bool,
    interactive: bool,
    connect_only: bool,
    host: bool,
    nick: Option<String>,
) -> io::Result<String> {
    if interactive && !dry_run {
        prerequisites::provision::begin()?;
    }
    let _pass = if dry_run || check {
        None
    } else {
        Some(exclusive()?)
    };
    let mut prefs = Preferences::load(cfg)?;
    let flag = |name: &str, fallback: bool| match std::env::var(name).as_deref() {
        Ok("1") => Ok(true),
        Ok("0") => Ok(false),
        Err(_) => Ok(fallback),
        _ => Err(io::Error::other(format!("{name} must be 0 or 1"))),
    };
    prefs.host = !connect_only && (host || flag("BN_TUNNEL_HOST", prefs.host)?);
    prefs.auto = flag("BN_TUNNEL_AUTO", prefs.auto)?;
    prefs.reports = flag("BN_TUNNEL_REPORTS", prefs.reports)?;
    prefs.lan = flag("BN_TUNNEL_LAN", prefs.lan)?;
    if let Some(s) = nick.or_else(|| std::env::var("BN_TUNNEL_NICK").ok()) {
        if !s.is_empty() && !settings::valid_name(&s, 20) {
            return Err(io::Error::other(
                "a nickname needs 1–20 letters, digits or dashes",
            ));
        }
        prefs.nick = (!s.is_empty()).then_some(s);
    }
    let checks = if interactive && !dry_run {
        if !prefs.host {
            // A failed install or cancelled login must not leave a requested
            // connect-only machine hosting while the watchdog retries.
            settings::update(&Preferences::path(), &[("bn.tunnelHost", Some("off"))])?;
            opt_out(&prefs)?;
        }
        prerequisites::provision::prepare(cfg, &mut prefs)?
    } else {
        prerequisites::inspect(cfg, &prefs, dry_run)
    };
    let summary = prefs.preview();
    if dry_run {
        let mode = if interactive {
            "\n  would ask before installing missing dependencies, signing in, authorizing host keys or sharing health"
        } else {
            "\n  use --interactive to offer dependency installation and login"
        };
        let reports = if prefs.reports && super::report::has_destination(cfg) {
            "\n  redacted health goes to the work-notes origin on change and every 15 minutes; disable with BN_TUNNEL_REPORTS=0"
        } else {
            ""
        };
        return Ok(format!(
            "would configure {summary}{}{mode}{reports}",
            checks.describe()
        ));
    }
    if check {
        checks.account()?;
        return Ok(format!(
            "ready: {summary}; Dev Tunnels signed in{}",
            checks.describe()
        ));
    }
    if prerequisites::find("git").is_none() {
        return Err(io::Error::other(
            "install git before saving machine settings",
        ));
    }
    let state = Preferences::path();
    let on = |yes: bool| Some(if yes { "on" } else { "off" });
    let account = checks.account();
    let mut changes = vec![("bn.tunnelNick", Some(prefs.nick.as_deref().unwrap_or("")))];
    // Apply opt-outs even offline, but never enable additional access after
    // a failed dependency, account or login check.
    for (key, enabled) in [
        ("bn.tunnelHost", prefs.host),
        ("bn.tunnelLan", prefs.lan),
        ("bn.tunnelAuto", prefs.auto),
        ("bn.tunnelReports", prefs.reports),
    ] {
        if !enabled || account.is_ok() {
            changes.push((key, on(enabled)));
        }
    }
    if let Ok(account) = &account {
        changes.extend([
            ("bn.tunnelName", Some(prefs.name.as_str())),
            ("bn.tunnelAccount", Some(*account)),
            ("bn.tunnelEnabled", on(true)),
        ]);
        if let Some(user) = checks.github.as_deref() {
            changes.push(("bn.tunnelGithubUser", Some(user)));
        }
    }
    settings::update(&state, &changes)?;
    opt_out(&prefs)?;
    let account = account.inspect_err(|_| {
        let _ = Report::new(
            prefs.host,
            prefs.host.then_some(false),
            checks.issue.unwrap_or(Reason::Prerequisites),
        )
        .publish();
    })?;
    prefs.enabled = true;
    prefs.account = Some(account.to_owned());
    pass(cfg, &prefs, false, true)?;
    Ok(format!("configured {summary}{}", checks.describe()))
}

fn opt_out(prefs: &Preferences) -> io::Result<()> {
    if !prefs.host {
        windows::stop("tunnel")?;
    }
    if (!prefs.host || !prefs.lan) && windows::lan_hosting() {
        windows::stop("workspan-sshd")?;
    }
    Ok(())
}

fn tailnet() -> BTreeMap<String, bool> {
    let mut states = BTreeMap::new();
    if !std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join("tailscale").is_file())
    {
        return states;
    }
    let Ok(exe) = std::env::current_exe() else {
        return states;
    };
    let Some(exe) = exe.to_str() else {
        return states;
    };
    let output = RealRunner.run_with_timeout(
        exe,
        &["machine", "tailnet", "--sync", "--json"],
        Duration::from_secs(35),
    );
    if let Some(data) = output
        .ok_stdout()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    {
        if let Some(rows) = data.pointer("/data/machines").and_then(|v| v.as_array()) {
            for row in rows {
                if let Some(name) = row["name"].as_str().filter(|s| settings::valid_name(s, 63)) {
                    states.insert(name.to_owned(), row["state"] == "ok");
                }
            }
        }
    }
    states
}

fn status(ok: bool) -> &'static str {
    if ok {
        "ok"
    } else {
        "down"
    }
}

fn keep_nodes(cfg: &Config, states: &mut BTreeMap<String, bool>) -> io::Result<()> {
    let now = bn_core::util::now_epoch_secs();
    let mut body = String::new();
    let nodes = mesh::nodes(&mesh::conf())?;
    for (name, node) in nodes {
        let to = mesh::probe(&name, "true").is_some();
        let me = if node.alias.is_empty() {
            mesh::local_alias(cfg)
        } else {
            node.alias.clone()
        };
        let mut ready = true;
        if node.back == "reverse" {
            let result = match node.local {
                Some(22) if tunnels::listening(22) => Ok(()),
                Some(22) => Err(io::Error::other("system sshd is not listening")),
                Some(port)
                    if windows::listening(&windows::Task::Sshd { port, lan: true }, port, true) =>
                {
                    Ok(())
                }
                Some(port) => tunnels::ensure_sshd(port, false),
                None => Err(io::Error::other("missing saved local SSH port")),
            };
            if let Err(e) = result.and_then(|_| windows::reverse(&name, &node)) {
                ready = false;
                eprintln!("{name}: {e}");
            }
        }
        let back = if node.back == "none" {
            "-"
        } else {
            status(to && ready && settings::valid_name(&me,32) && mesh::probe(&name,
                &format!("ssh -oBatchMode=yes -oConnectTimeout=6 -oStrictHostKeyChecking=yes -oClearAllForwardings=yes -- {me} true")).is_some())
        };
        body.push_str(&format!("{name} fwd={} back={back} {now}\n", status(to)));
        states.insert(name, to && back != "down");
    }
    if !body.is_empty() || mesh::cache("mesh.status").exists() {
        settings::write(&mesh::cache("mesh.status"), &body)?;
    }
    Ok(())
}

fn fresh(file: &str, ttl: u64) -> bool {
    mesh::cache(file)
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|elapsed| elapsed.as_secs() < ttl)
}

fn publish(states: BTreeMap<String, bool>) -> io::Result<()> {
    let path = mesh::cache("tunnels.status");
    let mut body = String::new();
    for (name, ok) in states {
        body.push_str(&format!("{name} {}\n", status(ok)));
    }
    if !settings::write(&path, &body)? {
        // A successful check of an unchanged host list still renews freshness.
        std::fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(SystemTime::now())?;
    }
    Ok(())
}

fn pass(cfg: &Config, prefs: &Preferences, once: bool, setup: bool) -> io::Result<()> {
    let mut states = tailnet();
    let reachable: BTreeSet<_> = states
        .iter()
        .filter(|(_, ok)| **ok)
        .map(|(n, _)| n.clone())
        .collect();
    let config = ssh_dir().join("config");
    let previous = settings::read(&config)?;
    settings::validate_blocks(&previous, "tunnel")?;
    let known = tunnels::managed_names(&previous);
    let mut errors = Vec::new();
    let client = tunnels::Client::new();
    let legacy_host = settings::read(&ssh_dir().join("bn-sshd/sshd_config"))?
        .starts_with("# Written by workspan tunnel-host.");
    let configured = prefs.enabled || !known.is_empty() || legacy_host;
    // A signed-in CLI is the legacy opt-in. Never assign an existing set of
    // routes to a newly observed account without explicit setup.
    let auto = prefs.auto
        && !configured
        && (prefs.account.is_some() || {
            if let Ok(account) = client.account() {
                settings::update(
                    &Preferences::path(),
                    &[("bn.tunnelAccount", Some(&account))],
                )?;
                true
            } else {
                false
            }
        });
    let enrolled = configured || auto;
    let hosting = prefs.host
        && (prefs.enabled || legacy_host || prefs.auto && enrolled && tunnels::sshd_available());
    let connecting = prefs.enabled || !known.is_empty() || prefs.auto && enrolled;
    let mut reason = if enrolled && prefs.host && prefs.auto && !hosting {
        Reason::NoSshd
    } else {
        Reason::Healthy
    };
    if let Err(e) = opt_out(prefs) {
        errors.push(e.to_string());
    }
    let needs_repair = setup
        || !fresh("machine-maintain.repaired", 900)
        || hosting && windows::host_state(prefs.port).is_none()
        || states.values().any(|ok| !ok)
        || hosting
            && !windows::listening(
                &windows::Task::Sshd {
                    port: prefs.port,
                    lan: prefs.lan,
                },
                prefs.port,
                prefs.lan,
            )
        || mesh::tunnel_status()
            .is_none_or(|(fresh, text)| !fresh || text.lines().any(|l| l.ends_with(" down")));
    if (hosting || connecting)
        && needs_repair
        && (setup || !windows::cooling_down(prefs.port, &known))
    {
        match client.verify_account() {
            Ok(()) => {
                if hosting {
                    if let Err(e) = client.host(prefs) {
                        reason = Reason::Service;
                        errors.push(e.to_string());
                    }
                }
                if connecting {
                    if let Err(e) = client.connect(prefs, &reachable) {
                        errors.push(e.to_string());
                    }
                }
                if errors.is_empty() {
                    settings::write(
                        &mesh::cache("machine-maintain.repaired"),
                        &bn_core::util::now_epoch_secs().to_string(),
                    )?;
                }
            }
            Err(e) => {
                reason = match e.kind() {
                    io::ErrorKind::PermissionDenied => Reason::SignedOut,
                    io::ErrorKind::InvalidData => Reason::Account,
                    _ => Reason::Service,
                };
                errors.push(format!("{e}; run workspan machine setup --check"));
            }
        }
    }
    if config.try_exists()? {
        let _lock = settings::lock(&ssh_dir())?;
        let old = settings::read(&config)?;
        let new = settings::select_routes(&old, &states)?;
        if old != new {
            settings::write(&config, &new)?;
        }
    }
    let mut host = None;
    if hosting {
        let listener = windows::listening(
            &windows::Task::Sshd {
                port: prefs.port,
                lan: prefs.lan,
            },
            prefs.port,
            prefs.lan,
        );
        let state = windows::host_state(prefs.port);
        let live = listener && state.as_deref() == Some("running");
        if !live && reason == Reason::Healthy {
            reason = if !listener {
                Reason::Listener
            } else if state.as_deref() == Some("rate-limited") {
                Reason::Throttled
            } else {
                Reason::Relay
            };
        }
        host = Some(live);
        states.insert("host".into(), live);
    }
    let current = settings::read(&config)?;
    std::thread::scope(|scope| {
        let mut probes = Vec::new();
        for name in tunnels::managed_names(&current) {
            if !reachable.contains(&name.to_ascii_lowercase()) {
                probes.push((name, scope.spawn(move || join::check_tunnel(name))));
            }
        }
        for (name, probe) in probes {
            states.insert(name.to_owned(), probe.join().unwrap_or(false));
        }
    });
    keep_nodes(cfg, &mut states)?;
    let active = !states.is_empty() || enrolled;
    if active {
        publish(states)?;
    }
    if active && !once {
        if let Err(e) = windows::ensure(windows::Task::Watch) {
            if reason == Reason::Healthy {
                reason = Reason::Watchdog;
            }
            errors.push(e.to_string());
        }
    }
    if enrolled {
        let report = Report::new(prefs.host, host, reason);
        report.publish()?;
        if prefs.reports {
            report.share(cfg, &prefs.name);
        }
    }
    if let Some(nick) = &prefs.nick {
        tmux_ok(&["set-option", "-g", "@bn_machine", nick]);
    } else if enrolled {
        tmux_ok(&["set-option", "-gu", "@bn_machine"]);
    }
    if !errors.is_empty() {
        return Err(io::Error::other(errors.join("; ")));
    }
    Ok(())
}

pub(super) fn maintain(cfg: &Config, once: bool, dry_run: bool) -> io::Result<String> {
    if dry_run {
        let prefs = Preferences::load(cfg)?;
        let nodes = mesh::nodes(&mesh::conf())?;
        return Ok(format!(
            "would check {} plain SSH joins; enrolled={}; {}",
            nodes.len(),
            prefs.enabled,
            prefs.preview()
        ));
    }
    reconcile(cfg, once, false)
}

pub(super) fn scheduled(cfg: &Config) -> io::Result<String> {
    reconcile(cfg, false, true)
}

fn reconcile(cfg: &Config, once: bool, scheduled: bool) -> io::Result<String> {
    let guard = match exclusive() {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            return Ok("machine maintenance already running".into())
        }
        lock => lock?,
    };
    let result = pass(cfg, &Preferences::load(cfg)?, once, false);
    if scheduled {
        let hosts = crate::cmd::agent::mesh::tunnel_hosts();
        if !hosts.is_empty() {
            crate::cmd::agent::mesh::directory::sync(&hosts);
        }
        drop(guard);
        crate::cmd::agent::outbox::flush();
    }
    result?;
    Ok("mesh checked".into())
}
