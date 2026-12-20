use super::{fleet, maintenance, mesh, report, settings, windows};
use crate::{cmd::agent::mesh::REMOTE_PATH, connect::ssh_dir, Config};
use bn_core::worker::transport::{RealSshRunner, SshRun, SshRunner};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::path::Path;
use std::time::Duration;

pub(super) fn valid_user(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub(super) fn username() -> io::Result<String> {
    let out = std::process::Command::new("id").arg("-un").output()?;
    let user = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || !valid_user(&user) {
        return Err(io::Error::other("cannot determine the local SSH user"));
    }
    Ok(user)
}

struct Target<'a> {
    host: &'a str,
    user: Option<&'a str>,
    port: u16,
}

impl<'a> Target<'a> {
    fn parse(value: &'a str) -> io::Result<Self> {
        let (user, address) = value
            .split_once('@')
            .map_or((None, value), |(u, h)| (Some(u), h));
        let (host, port) = address.rsplit_once(':').unwrap_or((address, "22"));
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0)
            .ok_or_else(|| io::Error::other("expected an SSH port from 1 to 65535"))?;
        if !valid_user(host) || host.starts_with('.') || user.is_some_and(|u| !valid_user(u)) {
            return Err(io::Error::other("expected [user@]host[:port]"));
        }
        Ok(Self { host, user, port })
    }

    fn block(&self, name: &str, reverse: bool) -> String {
        let mut body = format!(
            "Host {name}\n  HostName {}\n  Port {}\n",
            self.host, self.port
        );
        if let Some(user) = self.user {
            body.push_str(&format!("  User {user}\n"));
        }
        if reverse {
            body.push_str(&format!("  HostKeyAlias bn-mesh-{name}\n"));
        }
        body.push_str("  StrictHostKeyChecking accept-new\n  ConnectTimeout 8\n  ServerAliveInterval 15\n  ServerAliveCountMax 3\n  ControlMaster auto\n  ControlPath ~/.ssh/cm-%C\n  ControlPersist 10m");
        body
    }
}

fn check_name(name: &str) -> io::Result<()> {
    if !settings::valid_name(name, 32) {
        return Err(io::Error::other(
            "expected 1–32 letters, digits or dashes, starting with a letter or digit",
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Fleet {
        repo: String,
    },
    Upgrade(fleet::Upgrade),
    Report,
    Install {
        name: String,
        target: String,
        reverse: bool,
    },
    Remove {
        name: String,
    },
    Check {
        name: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Fleet(fleet::Snapshot),
    Upgrade(Result<String, String>),
    Report(Option<report::Report>),
    Key(String),
    Done,
}

pub(super) fn call(
    name: &str,
    config: Option<&Path>,
    req: Request,
    runner: &dyn SshRunner,
) -> io::Result<SshRun> {
    let mut argv = mesh::ssh_args(config);
    argv.extend([
        "--".into(),
        name.into(),
        format!("{REMOTE_PATH} workspan machine mesh-v1"),
    ]);
    let body = serde_json::to_vec(&req)?;
    Ok(runner.run(&argv, Some(&body), Duration::from_secs(24)))
}

pub(super) fn check_tunnel(name: &str) -> bool {
    let Ok(SshRun::Spawned {
        status: Some(code),
        stdout,
        ..
    }) = call(name, None, Request::Report, &RealSshRunner)
    else {
        return false;
    };
    if code == 0 {
        if let Ok(Reply::Report(Some(snapshot))) = serde_json::from_str(&stdout) {
            if let Err(e) = snapshot.cache_peer(name) {
                eprintln!("{name}: could not cache host report: {e}");
            }
        }
    }
    // Older peers reject Report, but their remote exit status still proves
    // SSH reached the machine. Do not overwrite their last verified report.
    code != 255
}

fn request(name: &str, config: Option<&Path>, req: Request) -> io::Result<Reply> {
    if let SshRun::Spawned {
        status: Some(0),
        stdout,
        ..
    } = call(name, config, req, &RealSshRunner)?
    {
        if let Ok(reply) = serde_json::from_str(&stdout) {
            return Ok(reply);
        }
    }
    Err(io::Error::other(format!("{name}: mesh-v1 request failed; verify SSH trust, compatible Workspan and an existing id_ed25519 key on the peer")))
}

pub(super) fn peer(cfg: &Config) -> io::Result<String> {
    if std::env::var_os("SSH_CONNECTION").is_none() {
        return Err(io::Error::other("expected an SSH mesh request"));
    }
    let mut bytes = Vec::new();
    io::stdin().take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(io::Error::other("oversized mesh-v1 request"));
    }
    let req: Request = serde_json::from_slice(&bytes)?;
    let dir = ssh_dir();
    let path = dir.join("config");
    let reply = match req {
        Request::Fleet { repo } => Reply::Fleet(fleet::snapshot(cfg, &repo)?),
        Request::Upgrade(request) => Reply::Upgrade(request.run().map_err(|e| e.to_string())),
        Request::Report => Reply::Report(report::local()),
        Request::Check { name } => {
            check_name(&name)?;
            let mut args = mesh::ssh_args(None);
            args.insert(0, "-oStrictHostKeyChecking=accept-new".into());
            args.extend(["--", &name, "true"].map(String::from));
            if !matches!(
                RealSshRunner.run(&args, None, Duration::from_secs(12)),
                SshRun::Spawned {
                    status: Some(0),
                    ..
                }
            ) {
                return Err(io::Error::other("return path unavailable"));
            }
            Reply::Done
        }
        req @ (Request::Install { .. } | Request::Remove { .. }) => {
            let _lock = settings::lock(&dir)?;
            let (name, body, reply) = match req {
                Request::Install {
                    name,
                    target,
                    reverse,
                } => {
                    check_name(&name)?;
                    let key = settings::public_key(&settings::read(&dir.join("id_ed25519.pub"))?)?;
                    let body = Target::parse(&target)?.block(&name, reverse);
                    (name, body, Reply::Key(key))
                }
                Request::Remove { name } => {
                    check_name(&name)?;
                    (name, String::new(), Reply::Done)
                }
                _ => unreachable!(),
            };
            if mesh::nodes(&mesh::conf())?.contains_key(&name) {
                return Err(io::Error::other("the return alias belongs to a local join"));
            }
            let before = settings::read(&path)?;
            let after = settings::replace(&before, &format!("mesh {name}"), &body)?;
            if before != after {
                settings::write(&path, &after)?;
            }
            reply
        }
    };
    Ok(serde_json::to_string(&reply)?)
}

fn save(conf: &Path, name: &str, node: Option<&mesh::Node>) -> io::Result<()> {
    let local = node.and_then(|n| n.local).map(|p| p.to_string());
    let remote = node.and_then(|n| n.remote).map(|p| p.to_string());
    settings::update(
        conf,
        &[
            (
                &format!("mesh.{name}.target"),
                node.map(|n| n.target.as_str()),
            ),
            (&format!("mesh.{name}.back"), node.map(|n| n.back.as_str())),
            (
                &format!("mesh.{name}.alias"),
                node.map(|n| n.alias.as_str()),
            ),
            (&format!("mesh.{name}.lport"), local.as_deref()),
            (&format!("mesh.{name}.rport"), remote.as_deref()),
        ],
    )
}

fn staged_config(
    dir: &Path,
    config: &str,
    name: &str,
    target: &Target,
    ssh: &dyn SshRunner,
) -> io::Result<tempfile::NamedTempFile> {
    let mut draft = tempfile::NamedTempFile::new_in(dir)?;
    draft.write_all(config.as_bytes())?;
    let mut args = mesh::ssh_args(Some(draft.path()));
    args.extend(["-G", "--", name].map(String::from));
    let inspect = ssh.run(&args, None, Duration::from_secs(5));
    let SshRun::Spawned {
        status: Some(0),
        stdout,
        ..
    } = inspect
    else {
        return Err(io::Error::other("could not verify effective SSH settings"));
    };
    let effective = |key: &str| stdout.lines().find_map(|line| line.strip_prefix(key));
    if effective("hostname ") != Some(target.host)
        || effective("port ") != Some(&target.port.to_string())
        || target
            .user
            .is_some_and(|user| effective("user ") != Some(user))
    {
        return Err(io::Error::other(
            "existing SSH settings shadow this alias; choose another name",
        ));
    }
    args.truncate(args.len() - 3);
    args.extend(["--", name, "true"].map(String::from));
    if !matches!(
        ssh.run(&args, None, Duration::from_secs(15)),
        SshRun::Spawned {
            status: Some(0),
            ..
        }
    ) {
        return Err(io::Error::other(
            "SSH failed: verify the host key and authorize your login key on the target first",
        ));
    }
    Ok(draft)
}

pub(super) fn join(
    cfg: &Config,
    name: &str,
    target: &str,
    back: Option<&str>,
    no_back: bool,
    dry_run: bool,
) -> io::Result<String> {
    let name = name.to_ascii_lowercase();
    check_name(&name)?;
    let alias = mesh::local_alias(cfg);
    if alias == name {
        return Err(io::Error::other("cannot join this machine to itself"));
    }
    let dest = Target::parse(target)?;
    if let Some(address) = back {
        Target::parse(address)?;
        if matches!(address, "none" | "reverse") {
            return Err(io::Error::other("provide an explicit address for --back"));
        }
    }
    let back = back.unwrap_or(if no_back { "none" } else { "reverse" });
    if !no_back {
        check_name(&alias)?;
    }
    let description = format!("{name} → {target}, return: {back}");
    if dry_run {
        return Ok(format!("would join {description}"));
    }
    let _pass = maintenance::exclusive()?;
    let dir = ssh_dir();
    let _lock = settings::lock(&dir)?;
    let old = mesh::nodes(&mesh::conf())?.remove(&name);
    let config = dir.join("config");
    let keys = dir.join("authorized_keys");
    let before = settings::read(&config)?;
    let auth = settings::read(&keys)?;
    let section = format!("mesh {name}");
    if old.as_ref().is_some_and(|n| {
        n.target != target || n.back != back || !n.alias.is_empty() && n.alias != alias
    }) || old.is_none()
        && (settings::section(&before, &section)?.is_some()
            || settings::section(&auth, &section)?.is_some())
    {
        return Err(io::Error::other(
            "alias already in use; leave the existing join or choose another name",
        ));
    }
    let after = settings::replace(&before, &section, &dest.block(&name, false))?;
    let draft = staged_config(&dir, &after, &name, &dest, &RealSshRunner)?;
    let mut node = mesh::Node {
        target: target.into(),
        back: back.into(),
        alias: alias.clone(),
        ..Default::default()
    };
    if !no_back {
        let reverse = back == "reverse";
        let address = if reverse {
            let local = super::tunnels::local_sshd(&alias)?;
            let remote = old
                .and_then(|n| n.remote)
                .unwrap_or_else(|| super::tunnels::port_for(&format!("mesh-{alias}")));
            node.local = Some(local);
            node.remote = Some(remote);
            format!("{}@127.0.0.1:{remote}", username()?)
        } else {
            back.to_owned()
        };
        let req = Request::Install {
            name: alias.clone(),
            target: address,
            reverse,
        };
        let Reply::Key(key) = request(&name, Some(draft.path()), req)? else {
            return Err(io::Error::other("missing peer public key"));
        };
        let key = settings::public_key(&key)?;
        if let Some(block) = settings::section(&auth, &section)? {
            if !block
                .lines()
                .any(|line| settings::public_key(line).is_ok_and(|k| k == key))
            {
                return Err(io::Error::other(
                    "peer login key changed; verify it before leaving and joining again",
                ));
            }
        }
        save(&mesh::conf(), &name, Some(&node))?;
        settings::write(&keys, &settings::replace(&auth, &section, &key)?)?;
    } else {
        save(&mesh::conf(), &name, Some(&node))?;
    }
    settings::write(&config, &after)?;
    drop(_lock);
    if !no_back {
        if back == "reverse" {
            windows::reverse(&name, &node)?;
        }
        for attempt in 0..5 {
            if matches!(
                request(
                    &name,
                    None,
                    Request::Check {
                        name: alias.clone()
                    }
                ),
                Ok(Reply::Done)
            ) {
                return Ok(format!("joined {description}"));
            }
            if back != "reverse" || attempt == 4 {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        return Err(io::Error::other(format!("joined {name}, but the return path failed; check sshd and `workspan machine mesh` or run `workspan machine leave {name}`")));
    }
    Ok(format!("joined {description}"))
}

pub(super) fn leave(cfg: &Config, name: &str, dry_run: bool) -> io::Result<String> {
    let name = name.to_ascii_lowercase();
    check_name(&name)?;
    if dry_run {
        return Ok(format!(
            "would remove the {name} join, its managed trust and return path"
        ));
    }
    let _pass = maintenance::exclusive()?;
    let dir = ssh_dir();
    let _lock = settings::lock(&dir)?;
    let Some(node) = mesh::nodes(&mesh::conf())?.remove(&name) else {
        return Ok(format!("{name}: no local join"));
    };
    let section = format!("mesh {name}");
    let mut edits = Vec::new();
    for file in ["authorized_keys", "config"] {
        let path = dir.join(file);
        let before = settings::read(&path)?;
        let after = settings::replace(&before, &section, "")?;
        if before != after {
            edits.push((path, after));
        }
    }
    let mut detail = String::new();
    if node.back != "none" {
        let alias = if node.alias.is_empty() {
            mesh::local_alias(cfg)
        } else {
            node.alias
        };
        if !edits.iter().any(|(path, _)| path.ends_with("config"))
            || !matches!(
                request(&name, None, Request::Remove { name: alias }),
                Ok(Reply::Done)
            )
        {
            detail = "; peer unreachable or unsupported, its SSH block may remain".into();
        }
        if node.back == "reverse" {
            if let Err(e) = windows::stop(&format!("mesh-{name}")) {
                detail.push_str(&format!("; {e}; check the legacy return window manually"));
            }
        }
    }
    for (path, after) in edits {
        settings::write(&path, &after)?;
    }
    save(&mesh::conf(), &name, None)?;
    Ok(format!("left {name}{detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::worker::transport::FakeSshRunner;

    #[test]
    fn join_proves_the_requested_route_before_publishing_settings() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let config = dir.path().join("config");
        let original = "Host mine\r\n  User me\r\n";
        settings::write(&config, original).unwrap();
        let target = Target::parse("alice@station.lan:2222").unwrap();
        let body = target.block("station", false);
        let proposed = settings::replace(original, "mesh station", &body).unwrap();
        let ssh = FakeSshRunner::new(vec![
            SshRun::Spawned {
                status: Some(0),
                stdout: "hostname station.lan\nport 2222\nuser alice\n".into(),
                stderr: String::new(),
            },
            SshRun::Spawned {
                status: Some(255),
                stdout: String::new(),
                stderr: "Host key verification failed".into(),
            },
        ]);
        assert!(staged_config(dir.path(), &proposed, "station", &target, &ssh).is_err());
        assert_eq!(settings::read(&config).unwrap(), original);
        assert!(ssh.calls.borrow()[1]
            .iter()
            .any(|arg| arg == "-oStrictHostKeyChecking=yes"));
        assert!(Target::parse("alice@host\nHost *").is_err());
        assert!(Target::parse("alice@-oProxyCommand=bad").is_err());
    }

    #[test]
    fn rejoin_and_leave_preserve_unmanaged_keys_and_machine_settings() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let conf = dir.path().join("mesh.conf");
        settings::write(&conf, "[mesh \"box\"]\n\textra = untouched\n").unwrap();
        let node = mesh::Node {
            target: "user@host".into(),
            back: "reverse".into(),
            alias: "laptop".into(),
            local: Some(22),
            remote: Some(2835),
        };
        let original = "ssh-ed25519 AAAAmine me\r\n";
        let mut auth = original.to_string();
        for _ in 0..2 {
            save(&conf, "box", Some(&node)).unwrap();
            auth = settings::replace(&auth, "mesh box", "ssh-ed25519 AAAApeer").unwrap();
        }
        assert_eq!(auth.matches("AAAApeer").count(), 1);
        assert_eq!(mesh::nodes(&conf).unwrap()["box"].remote, Some(2835));
        save(&conf, "box", None).unwrap();
        assert!(mesh::nodes(&conf).unwrap().is_empty());
        assert_eq!(
            settings::values(&conf).unwrap()["mesh.box.extra"],
            "untouched"
        );
        assert_eq!(settings::replace(&auth, "mesh box", "").unwrap(), original);
        assert!(
            settings::replace("# >>> bn mesh box >>>\nother user's key\n", "mesh box", "").is_err()
        );
        assert!(settings::public_key("ssh-ed25519 AAAA\nssh-ed25519 EXTRA").is_err());
    }
}
