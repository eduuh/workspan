use super::{
    join,
    maintenance::{unattended::Unattended, Preferences},
    prerequisites, settings,
    windows::{self, Task},
};
use crate::connect::ssh_dir;
use bn_core::runner::CommandRunner;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub(super) fn port_for(name: &str) -> u16 {
    // POSIX cksum, including its little-endian length suffix. Existing hosts
    // derive the same port on Linux and macOS.
    let mut crc = 0u32;
    let length = name.len().to_le_bytes();
    for byte in name
        .to_ascii_lowercase()
        .bytes()
        .chain(length.into_iter().take_while(|b| *b != 0))
    {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c11db7 } else { 0 };
        }
    }
    2300 + (!crc % 700) as u16
}

pub(super) fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(
        &(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(400),
    )
    .is_ok()
}

fn sshd() -> io::Result<PathBuf> {
    prerequisites::find("sshd")
        .into_iter()
        .chain([
            PathBuf::from("/usr/sbin/sshd"),
            sshd_home().join("usr/sbin/sshd"),
        ])
        .find(|p| prerequisites::executable(p))
        .ok_or_else(|| {
            io::Error::other("install OpenSSH server (sshd) or use machine setup --connect-only")
        })?
        .canonicalize()
}

fn sshd_home() -> PathBuf {
    std::env::var_os("BN_TUNNEL_SSHD_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".local/share/bn/openssh")
        })
}

fn unpacked_root(daemon: &std::path::Path) -> Option<PathBuf> {
    let home = sshd_home().canonicalize().ok()?;
    (daemon == home.join("usr/sbin/sshd").as_path()).then_some(home)
}

fn sshd_command(daemon: &std::path::Path) -> Command {
    let mut command = Command::new(daemon);
    if let Some(home) = unpacked_root(daemon) {
        if let Ok(paths) = std::env::join_paths(
            ["x86_64-linux-gnu", "aarch64-linux-gnu"].map(|arch| home.join("usr/lib").join(arch)),
        ) {
            command.env("LD_LIBRARY_PATH", paths);
        }
    }
    command
}

pub(super) fn sshd_available() -> bool {
    sshd().is_ok()
}

fn sshd_config(port: u16, lan: bool) -> io::Result<String> {
    let dir = ssh_dir();
    let dir = dir
        .to_str()
        .filter(|p| !p.contains(['\r', '\n', '"', '\\', '%']))
        .ok_or_else(|| io::Error::other("unsupported SSH path"))?;
    let user = join::username()?;
    let listen = if lan { "0.0.0.0" } else { "127.0.0.1" };
    let mut body = format!("# Written by workspan machine\nPort {port}\nListenAddress {listen}\nHostKey \"{dir}/bn-sshd/host_ed25519\"\nPidFile none\nAuthorizedKeysFile \"{dir}/authorized_keys\"\nPubkeyAuthentication yes\nAuthenticationMethods publickey\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nPermitRootLogin no\nAllowUsers {user}\nSubsystem sftp internal-sftp\nClientAliveInterval 30\nClientAliveCountMax 3\nAllowTcpForwarding local\n");
    if let Some(home) = unpacked_root(&sshd()?) {
        for (helper, setting) in [
            ("sshd-session", "SshdSessionPath"),
            ("sshd-auth", "SshdAuthPath"),
        ] {
            let path = home.join("usr/lib/openssh").join(helper);
            if prerequisites::executable(&path) {
                let path = path
                    .to_str()
                    .filter(|s| !s.contains(['\r', '\n', '"', '\\', '%']))
                    .ok_or_else(|| io::Error::other("unsupported OpenSSH helper path"))?;
                body.push_str(&format!("{setting} \"{path}\"\n"));
            }
        }
    }
    Ok(body)
}

pub(super) fn serve_sshd(port: u16, lan: bool) -> io::Result<()> {
    let config = ssh_dir().join("bn-sshd/workspan.conf");
    if settings::read(&config)? != sshd_config(port, lan)? {
        return Err(io::Error::other("unexpected managed sshd configuration"));
    }
    let mut cmd = sshd_command(&sshd()?);
    cmd.args(["-D", "-e", "-f"])
        .arg(config)
        .stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec())
    }
    #[cfg(not(unix))]
    {
        cmd.status()?;
        Ok(())
    }
}

pub(super) fn configured_port() -> io::Result<Option<u16>> {
    for name in ["workspan.conf", "sshd_config", "sshd_config.off"] {
        let body = settings::read(&ssh_dir().join("bn-sshd").join(name))?;
        if let Some(value) = body.lines().find_map(|l| l.trim().strip_prefix("Port ")) {
            return value
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .map(Some)
                .ok_or_else(|| io::Error::other("invalid saved SSH port"));
        }
    }
    Ok(None)
}

pub(super) fn ensure_sshd(port: u16, lan: bool) -> io::Result<()> {
    let state = ssh_dir().join("bn-sshd");
    settings::private_dir(&state)?;
    let task = Task::Sshd { port, lan };
    if windows::listening(&task, port, lan) {
        return Ok(());
    }
    let daemon = sshd()?;
    let key = state.join("host_ed25519");
    if !key.try_exists()?
        && !Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .stdin(Stdio::null())
            .status()?
            .success()
    {
        return Err(io::Error::other("could not create the user sshd host key"));
    }
    let path = state.join("workspan.conf");
    let before = settings::read(&path)?;
    if !before.is_empty() && !before.starts_with("# Written by workspan machine\n") {
        return Err(io::Error::other(
            "refusing to overwrite an unmanaged sshd configuration",
        ));
    }
    settings::write(&path, &sshd_config(port, lan)?)?;
    if !sshd_command(&daemon)
        .args(["-t", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .status()?
        .success()
    {
        return Err(io::Error::other("sshd rejected its settings"));
    }
    windows::stop("workspan-sshd")?;
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).map_err(|_| {
        io::Error::other(format!(
            "SSH port {port} is already in use; stop the old host first"
        ))
    })?;
    windows::ensure(task)?;
    for _ in 0..30 {
        if windows::listening(&Task::Sshd { port, lan }, port, lan) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other(
        "cannot verify owned sshd listener in workspan-tunnels:workspan-sshd",
    ))
}

pub(super) fn local_sshd(alias: &str) -> io::Result<u16> {
    if listening(22) {
        return Ok(22);
    }
    let port = configured_port()?.unwrap_or_else(|| port_for(alias));
    if !windows::listening(&Task::Sshd { port, lan: true }, port, true) {
        ensure_sshd(port, false)?;
    }
    Ok(port)
}

#[derive(Clone, Debug)]
pub(super) struct Host {
    id: String,
    pub name: String,
    pub labels: Vec<String>,
    pub connections: Option<u64>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with(['-', '.'])
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b))
}

fn labels(tunnel: &Value) -> io::Result<Vec<String>> {
    let array = tunnel
        .get("labels")
        .and_then(Value::as_array)
        .ok_or_else(|| io::Error::other("missing Dev Tunnel labels"))?;
    array
        .iter()
        .map(|l| {
            l.as_str()
                .filter(|s| settings::valid_name(s, 128))
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other("invalid Dev Tunnel label"))
        })
        .collect()
}

fn check_access(item: &Value) -> io::Result<()> {
    if item.get("accessControl").is_some_and(|policy| {
        policy
            .to_string()
            .to_ascii_lowercase()
            .contains("anonymous")
    }) {
        return Err(io::Error::other(
            "remove anonymous access before using this Dev Tunnel",
        ));
    }
    Ok(())
}

fn discovery(list: &Value) -> io::Result<Vec<Host>> {
    let error =
        || io::Error::other("incomplete Dev Tunnels discovery; preserving configured hosts");
    let items = list
        .get("tunnels")
        .and_then(Value::as_array)
        .ok_or_else(error)?;
    if list.get("nextLink").is_some_and(|v| !v.is_null())
        || list
            .get("errors")
            .is_some_and(|v| v.as_array().is_none_or(|e| !e.is_empty()))
    {
        return Err(error());
    }
    let mut names = BTreeSet::new();
    items
        .iter()
        .map(|item| {
            let name = item
                .get("description")
                .and_then(Value::as_str)
                .filter(|n| settings::valid_name(n, 63))
                .ok_or_else(error)?;
            let id = item
                .get("tunnelId")
                .and_then(Value::as_str)
                .filter(|id| valid_id(id))
                .ok_or_else(error)?;
            let labels = labels(item)?;
            if matches!(name, "watch" | "host")
                || !names.insert(name.to_ascii_lowercase())
                || !labels.iter().any(|s| s == "bn-host")
            {
                return Err(error());
            }
            Ok(Host {
                id: id.into(),
                name: name.into(),
                labels,
                connections: item
                    .pointer("/status/hostConnections")
                    .or_else(|| item.get("hostConnections"))
                    .and_then(Value::as_u64),
            })
        })
        .collect()
}

pub(super) struct Client<'a> {
    pub path: String,
    runner: &'a dyn CommandRunner,
}

impl Client<'static> {
    pub(super) fn new() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let path = prerequisites::find("devtunnel")
            .into_iter()
            .chain([
                home.join("bin/devtunnel"),
                home.join(".local/bin/devtunnel"),
            ])
            .find(|p| prerequisites::executable(p))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "devtunnel".into());
        Self {
            path,
            runner: &Unattended,
        }
    }
}

impl Client<'_> {
    pub(super) fn hosts(&self) -> io::Result<Vec<Host>> {
        discovery(&self.json(&["list", "--labels", "bn-host", "-j"])?)
    }

    fn run(&self, args: &[&str]) -> io::Result<String> {
        let out = self
            .runner
            .run_with_timeout(&self.path, args, Duration::from_secs(35));
        if !out.success {
            return Err(io::Error::other(format!(
                "devtunnel {} failed; check installation, network and sign-in",
                args[0]
            )));
        }
        Ok(out.stdout)
    }

    fn json(&self, args: &[&str]) -> io::Result<Value> {
        Ok(serde_json::from_str(&self.run(args)?)?)
    }

    pub(super) fn account(&self) -> io::Result<String> {
        let output =
            self.runner
                .run_with_timeout(&self.path, &["user", "show"], Duration::from_secs(10));
        let user = output.stdout.to_ascii_lowercase();
        if !output.success && !user.contains("not logged in") {
            let message = if output.stderr.to_ascii_lowercase().contains("icu") {
                "devtunnel requires ICU; install the ICU runtime for this platform".into()
            } else {
                format!(
                    "cannot check Dev Tunnels login; verify `devtunnel --version` and `{}`",
                    prerequisites::login_command()
                )
            };
            return Err(io::Error::other(message));
        }
        user.lines()
            .find_map(|line| line.trim().strip_prefix("logged in as "))
            .map(|s| s.trim_end_matches('.'))
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "Dev Tunnels signed out; run `{}` on the same account as your peers",
                        prerequisites::login_command()
                    ),
                )
            })
    }

    pub(super) fn verify_account(&self) -> io::Result<()> {
        if settings::values(&Preferences::path())?.get("bn.tunnelaccount") != Some(&self.account()?)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Dev Tunnels account changed or unconfirmed; check your sign-in and machine setup",
            ));
        }
        Ok(())
    }

    fn ports(&self, id: &str) -> io::Result<Vec<u16>> {
        if !valid_id(id) {
            return Err(io::Error::other("invalid tunnel identifier"));
        }
        let data = self.json(&["port", "list", id, "-j"])?;
        let items = data
            .get("ports")
            .unwrap_or(&data)
            .as_array()
            .ok_or_else(|| io::Error::other("unknown Dev Tunnel port inventory"))?;
        items
            .iter()
            .map(|p| {
                check_access(p)?;
                p.get("portNumber")
                    .and_then(Value::as_u64)
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| io::Error::other("invalid tunnel port"))
            })
            .collect()
    }

    pub(super) fn checked_port(&self, id: &str) -> io::Result<u16> {
        let ports = self.ports(id)?;
        let [port] = ports.as_slice() else {
            return Err(io::Error::other(
                "tunnel must carry exactly the selected SSH port",
            ));
        };
        let data = self.json(&["show", id, "-j"])?;
        let tunnel = data.get("tunnel").unwrap_or(&data);
        check_access(tunnel)?;
        if !labels(tunnel)?.iter().any(|l| l == "bn-host") {
            return Err(io::Error::other("refusing an unmanaged tunnel"));
        }
        Ok(*port)
    }

    fn host_id(&self, prefs: &Preferences) -> io::Result<String> {
        let label = format!("bn-host-{}", prefs.name.to_ascii_lowercase());
        let lookup = || -> io::Result<Option<String>> {
            let list = self.json(&["list", "--labels", &label, "-j"])?;
            let Some(items) = list.get("tunnels").and_then(Value::as_array) else {
                return Err(io::Error::other("cannot discover this host's tunnel"));
            };
            if items.is_empty() && list.get("errors").is_none() && list.get("nextLink").is_none() {
                return Ok(None);
            }
            let [item] = items.as_slice() else {
                return Err(io::Error::other("ambiguous or partial host tunnel listing"));
            };
            if !labels(item)?.contains(&label)
                || item
                    .get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|n| !n.is_empty() && !prefs.name.eq_ignore_ascii_case(n))
            {
                return Err(io::Error::other("unexpected host tunnel owner"));
            }
            item.get("tunnelId")
                .and_then(Value::as_str)
                .filter(|id| valid_id(id))
                .map(|id| Some(id.into()))
                .ok_or_else(|| io::Error::other("invalid host tunnel id"))
        };
        if let Some(id) = lookup()? {
            return Ok(id);
        }
        self.run(&["create", "--labels", &label])?;
        lookup()?.ok_or_else(|| io::Error::other("new Dev Tunnel not visible yet; retry setup"))
    }

    pub(super) fn host(&self, prefs: &Preferences) -> io::Result<()> {
        let port = prefs.port;
        let id = self.host_id(prefs)?;
        let data = self.json(&["show", &id, "-j"])?;
        let tunnel = data.get("tunnel").unwrap_or(&data);
        check_access(tunnel)?;
        let current = labels(tunnel)?;
        let mut desired = vec!["bn-host".to_string()];
        if let Some(nick) = &prefs.nick {
            desired.push(format!("bn-nick-{}", nick.to_ascii_lowercase()));
        }
        if prefs.lan {
            let ip = lan_ip(self.runner)
                .ok_or_else(|| io::Error::other("LAN hosting needs a private IPv4 route"))?;
            desired.push(format!("bn-lan-{}", ip.to_string().replace('.', "-")));
        }
        for label in current
            .iter()
            .filter(|l| l.starts_with("bn-lan-") || l.starts_with("bn-nick-"))
        {
            if !desired.contains(label) {
                self.run(&["update", &id, "--remove-labels", label])?;
            }
        }
        for label in desired {
            if !current.contains(&label) {
                self.run(&["update", &id, "--add-labels", &label, "-d", &prefs.name])?;
            }
        }
        if self.ports(&id)?.is_empty() {
            self.run(&["port", "create", &id, "-p", &port.to_string()])?;
        }
        if self.checked_port(&id)? != port {
            return Err(io::Error::other(
                "existing Dev Tunnel uses a different port; review it before hosting",
            ));
        }
        authorize(self.runner)?;
        ensure_sshd(port, prefs.lan)?;
        windows::ensure(Task::Host { id, port })
    }

    pub(super) fn connect(
        &self,
        prefs: &Preferences,
        tailnet: &BTreeSet<String>,
    ) -> io::Result<()> {
        let hosts = self.hosts()?;
        let mut next = BTreeMap::new();
        let mut allocated = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        for host in hosts {
            if host.name.eq_ignore_ascii_case(&prefs.name)
                || tailnet.contains(&host.name.to_ascii_lowercase())
            {
                continue;
            }
            let port = self.checked_port(&host.id)?;
            if !allocated.insert(port) {
                return Err(io::Error::other("two Dev Tunnels need the same local port"));
            }
            let body = client_config(&host, port, &mut aliases)?;
            let task = Task::Connect {
                name: host.name.clone(),
                id: host.id,
                port,
            };
            if !windows::running(&task) && listening(port) {
                return Err(io::Error::other(format!(
                    "{}: port {port} is already occupied",
                    host.name
                )));
            }
            next.insert(host.name, (task, body));
        }
        self.verify_account()?;
        let dir = ssh_dir();
        let _lock = settings::lock(&dir)?;
        let config = dir.join("config");
        let before = settings::read(&config)?;
        let mut after = before.clone();
        for (name, (task, body)) in next {
            after = settings::replace(&after, &format!("tunnel {name}"), &body)?;
            windows::ensure(task)?;
        }
        // Only prune blocks tagged with this account by the native writer.
        // Legacy blocks have no account identity; leave them for the bridge.
        for name in managed_names(&before) {
            if aliases.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let key = format!("tunnel {name}");
            if settings::section(&before, &key)?
                .is_some_and(|s| s.contains("\n# workspan authenticated tunnel\n"))
            {
                windows::stop(&format!("tunnel-{name}"))?;
                after = settings::replace(&after, &key, "")?;
            }
        }
        if before != after {
            settings::write(&config, &after)?;
        }
        Ok(())
    }
}

pub(super) fn managed_names(config: &str) -> Vec<&str> {
    config
        .lines()
        .filter_map(|l| l.strip_prefix("# >>> bn tunnel ")?.strip_suffix(" >>>"))
        .filter(|s| settings::valid_name(s, 63))
        .collect()
}

fn client_config(host: &Host, port: u16, aliases: &mut BTreeSet<String>) -> io::Result<String> {
    let mut names = vec![host.name.clone()];
    if let Some(nick) = host
        .labels
        .iter()
        .find_map(|s| s.strip_prefix("bn-nick-"))
        .filter(|s| settings::valid_name(s, 20))
    {
        if !nick.eq_ignore_ascii_case(&host.name) {
            names.push(nick.to_owned());
        }
    }
    if !names.iter().all(|n| aliases.insert(n.to_ascii_lowercase())) {
        return Err(io::Error::other("conflicting tunnel aliases"));
    }
    let user = std::env::var("BN_TUNNEL_USER").map_or_else(|_| join::username(), Ok)?;
    if !join::valid_user(&user) {
        return Err(io::Error::other("invalid BN_TUNNEL_USER"));
    }
    let mut body = String::from("# workspan authenticated tunnel\n");
    if let Some(ip) = host
        .labels
        .iter()
        .find_map(|s| s.strip_prefix("bn-lan-"))
        .and_then(|s| s.replace('-', ".").parse::<Ipv4Addr>().ok())
        .filter(Ipv4Addr::is_private)
    {
        body.push_str(&format!("Match originalhost {} exec \"nc -z -w 1 {ip} {port}\"\n  HostName {ip}\n  StrictHostKeyChecking yes\n",names.join(",")));
    }
    body.push_str(&format!("Host {}\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  HostKeyAlias bn-tunnel-{}\n  StrictHostKeyChecking accept-new\n  ServerAliveInterval 15\n  ServerAliveCountMax 4\n  ControlMaster auto\n  ControlPath ~/.ssh/cm-%C\n  ControlPersist 10m",names.join(" "),host.name));
    let key = match std::env::var_os("BN_TUNNEL_KEY")
        .filter(|key| !key.is_empty())
        .map(PathBuf::from)
    {
        Some(path) if !path.is_file() => {
            return Err(io::Error::other(
                "configured tunnel identity unavailable; keeping existing SSH routes",
            ))
        }
        Some(path) => path,
        None => ssh_dir().join("bn_tunnel_ed25519"),
    };
    if key.is_file() {
        let path = key
            .to_str()
            .filter(|p| !p.contains(['\r', '\n', '"', '\\', '%', '$']))
            .ok_or_else(|| io::Error::other("unsupported tunnel identity path"))?;
        body.push_str(&format!("\n  IdentityFile \"{path}\""));
        if ssh_dir().join("id_ed25519").is_file() {
            body.push_str("\n  IdentityFile ~/.ssh/id_ed25519");
        }
    }
    if std::env::var("BN_TUNNEL_FORWARD_AGENT").as_deref() == Ok("1") {
        body.push_str("\n  ForwardAgent yes");
    }
    Ok(body)
}

fn configured_github_account() -> io::Result<Option<String>> {
    let local = settings::values(&Preferences::path())?;
    Ok(std::env::var("BN_TUNNEL_GITHUB_USER")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| local.get("bn.tunnelgithubuser").cloned())
        .or_else(|| {
            crate::git::git_capture(
                &["config", "--global", "--get", "bn.tunnelGithubUser"],
                None,
                true,
            )
        }))
}

pub(super) fn github_configured() -> bool {
    !matches!(configured_github_account(), Ok(None))
}

pub(super) fn github_account(runner: &dyn CommandRunner) -> io::Result<String> {
    configured_github_account()?
        .or_else(|| {
            runner
                .run_with_timeout(
                    "gh",
                    &["api", "user", "--jq", ".login"],
                    Duration::from_secs(10),
                )
                .ok_stdout()
        })
        .filter(|name| settings::valid_name(name, 39))
        .ok_or_else(|| {
            io::Error::other(
                "run `gh auth login` or set BN_TUNNEL_GITHUB_USER to the GitHub account whose public SSH keys you trust",
            )
        })
}

fn authorize(runner: &dyn CommandRunner) -> io::Result<()> {
    let account = github_account(runner)?;
    let body = runner
        .run_with_timeout(
            "curl",
            &[
                "-q",
                "-fsS",
                "--max-time",
                "20",
                &format!("https://github.com/{account}.keys"),
            ],
            Duration::from_secs(25),
        )
        .ok_stdout()
        .ok_or_else(|| io::Error::other("GitHub keys unavailable; keeping current trust"))?;
    let keys = body
        .lines()
        .map(settings::public_key)
        .collect::<io::Result<Vec<_>>>()?
        .join("\n");
    let dir = ssh_dir();
    let _lock = settings::lock(&dir)?;
    let path = dir.join("authorized_keys");
    let old = settings::read(&path)?;
    let key = format!("tunnel github:{account}");
    if old
        .lines()
        .any(|l| l.starts_with("# >>> bn tunnel github:") && l != format!("# >>> bn {key} >>>"))
    {
        return Err(io::Error::other(
            "trusted GitHub account changed; review authorized_keys first",
        ));
    }
    settings::write(&path, &settings::replace(&old, &key, &keys)?)?;
    Ok(())
}

fn lan_ip(runner: &dyn CommandRunner) -> Option<Ipv4Addr> {
    let lookup = |cmd: &str, args: &[&str]| {
        runner
            .run_with_timeout(cmd, args, Duration::from_secs(3))
            .ok_stdout()
    };
    let address = if let Some(route) = lookup("ip", &["-4", "route", "get", "1.1.1.1"]) {
        route
            .split_whitespace()
            .skip_while(|s| *s != "src")
            .nth(1)?
            .to_owned()
    } else {
        let route = lookup("route", &["-n", "get", "default"])?;
        let interface = route
            .lines()
            .find_map(|s| s.trim().strip_prefix("interface: "))?;
        if !settings::valid_name(interface, 32) {
            return None;
        }
        lookup("ipconfig", &["getifaddr", interface])?
    };
    address.parse().ok().filter(Ipv4Addr::is_private)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::runner::FakeRunner;
    use serde_json::json;

    #[test]
    fn tunnel_discovery_rejects_incomplete_listings_and_unsafe_hosts() {
        let row = json!({"description":"station","tunnelId":"example.region","labels":["bn-host","bn-nick-lab"]});
        let hosts = discovery(&json!({"tunnels":[row]})).unwrap();
        assert_eq!(port_for(&hosts[0].name), 2782);
        assert_eq!(port_for("mesh-Laptop"), 2835);
        assert!(discovery(&json!({"tunnels":[],"nextLink":"more"})).is_err());
        assert!(discovery(&json!({"tunnels":[row,{"description":"unknown"}]})).is_err());
        assert!(discovery(&json!({"tunnels":[row,row]})).is_err());
        let runner = FakeRunner::new().on("devtunnel", &["user", "show"], "Not logged in");
        let client = Client {
            path: "devtunnel".into(),
            runner: &runner,
        };
        assert!(client.account().is_err());
        assert!(client.ports("example.region").is_err());
    }

    #[test]
    fn lan_labels_require_a_private_route_on_linux_or_mac() {
        let linux = FakeRunner::new().on(
            "ip",
            &["-4", "route", "get", "1.1.1.1"],
            "1.1.1.1 via 10.0.0.1 dev eth0 src 10.0.0.3",
        );
        let mac = FakeRunner::new()
            .on("route", &["-n", "get", "default"], "  interface: en0\n")
            .on("ipconfig", &["getifaddr", "en0"], "192.168.0.7");
        assert_eq!(lan_ip(&linux), Some(Ipv4Addr::new(10, 0, 0, 3)));
        assert_eq!(lan_ip(&mac), Some(Ipv4Addr::new(192, 168, 0, 7)));
        assert_eq!(lan_ip(&FakeRunner::new()), None);
    }
}
