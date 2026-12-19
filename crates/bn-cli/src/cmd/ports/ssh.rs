use super::{error, loopback, relay, store, Result, Spec};
use bn_core::worker::transport::{RealSshRunner, SshRun, SshRunner};
use netstat2::{get_sockets_info, AddressFamilyFlags, ProtocolFlags, ProtocolSocketInfo, TcpState};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn ssh() -> Command {
    let mut command = Command::new("ssh");
    if std::env::var_os("BN_SSH_DIR").is_some() {
        command
            .arg("-F")
            .arg(crate::connect::ssh_dir().join("config"));
    }
    command.args([
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oExitOnForwardFailure=yes",
        "-oControlPersist=no",
        "-oForkAfterAuthentication=no",
        "-oGatewayPorts=no",
        "-oForwardAgent=no",
        "-oForwardX11=no",
        "-oConnectTimeout=6",
        "-oServerAliveInterval=10",
        "-oServerAliveCountMax=3",
    ]);
    command
}

fn invoke(command: &Command) -> Result<String> {
    let argv: Vec<_> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    match RealSshRunner.run(&argv, None, Duration::from_secs(5)) {
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => Ok(stdout),
        SshRun::Spawned { status: None, .. } => {
            Err(error("ssh_timeout", "SSH control operation timed out"))
        }
        SshRun::Spawned { .. } => Err(error("ssh_failed", "SSH refused the operation")),
        SshRun::SpawnFailed(e) => Err(error("ssh_failed", e)),
    }
}

fn inspect(host: &str) -> Result<()> {
    let config = invoke(ssh().args(["-G", "--", host]))?;
    if !config.lines().any(|line| line.starts_with("hostname ")) {
        return Err(error(
            "ssh_config",
            "could not verify effective SSH configuration",
        ));
    }
    if config.lines().any(|line| {
        matches!(
            line.split_whitespace().next(),
            Some("localforward" | "remoteforward" | "dynamicforward")
        )
    }) {
        return Err(error(
            "inherited_forward",
            "use an SSH alias with no configured forwards",
        ));
    }
    Ok(())
}

pub(super) struct Process(pub Child);

impl Process {
    pub fn alive(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.0.stdin.take().is_some() {
            // Give a relay a chance to observe EOF and release its private socket.
            let deadline = Instant::now() + Duration::from_millis(500);
            while self.alive() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if self.alive() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn owns(pid: u32, spec: &Spec) -> Result<bool> {
    let family = if spec.ipv6 {
        AddressFamilyFlags::IPV6
    } else {
        AddressFamilyFlags::IPV4
    };
    let sockets = get_sockets_info(family, ProtocolFlags::TCP)
        .map_err(|_| error("ownership_unknown", "could not verify the listener owner"))?;
    Ok(sockets.iter().any(|socket| {
        matches!(&socket.protocol_socket_info, ProtocolSocketInfo::Tcp(tcp)
            if tcp.state == TcpState::Listen && tcp.local_port == spec.local
                && tcp.local_addr == loopback(spec.ipv6))
            && socket.associated_pids.contains(&pid)
    }))
}

pub(super) struct Link {
    rule: String,
    child: Option<Process>,
}

impl Link {
    pub fn alive(&mut self) -> bool {
        self.child.as_mut().is_none_or(Process::alive)
    }
}

pub(super) struct Connection {
    host: String,
    socket: PathBuf,
    master: Option<Process>,
    _dir: tempfile::TempDir,
}

impl Connection {
    pub fn connect(host: &str) -> Result<Self> {
        inspect(host)?;
        let dir = tempfile::Builder::new()
            .prefix("ssh-")
            .tempdir_in(store::runtime()?)?;
        let socket = dir.path().join("ctl");
        let mut conn = Self {
            host: host.to_owned(),
            socket,
            master: None,
            _dir: dir,
        };
        if ["forward", "cancel"].iter().any(|op| {
            invoke(
                ssh()
                    .arg("-G")
                    .arg("-S")
                    .arg(&conn.socket)
                    .args(["-O", op, "--", host]),
            )
            .is_err()
        }) {
            return Ok(conn);
        }
        let mut master = Process(
            ssh()
                .args(["-MN", "-oClearAllForwardings=yes", "-S"])
                .arg(&conn.socket)
                .args(["--", host])
                .stdin(Stdio::null())
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(9);
        while master.alive() && Instant::now() < deadline {
            if conn.socket.exists() && conn.control("check", None).is_ok() {
                conn.master = Some(master);
                return Ok(conn);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(error(
            "ssh_unavailable",
            format!("could not establish a private SSH connection to {host}"),
        ))
    }

    fn control(&self, op: &str, rule: Option<(&str, &str)>) -> Result<()> {
        // Never pick up new LocalForward entries from a config edited since
        // the master started, especially when cancelling an existing rule.
        let mut cmd = Command::new("ssh");
        cmd.args(["-F", "/dev/null", "-S"])
            .arg(&self.socket)
            .args(["-O", op]);
        if let Some((direction, mapping)) = rule {
            cmd.args([direction, mapping]);
        }
        invoke(cmd.args(["--", &self.host])).map(|_| ())
    }

    pub fn alive(&mut self) -> bool {
        self.master.as_mut().is_none_or(Process::alive)
    }

    pub fn add(&mut self, spec: &Spec) -> Result<Link> {
        if spec.reverse {
            if self.master.is_none() {
                return Err(error(
                    "reverse_unavailable",
                    "reverse requires OpenSSH control forwarding",
                ));
            }
            let mut cmd = Command::new("ssh");
            cmd.args(["-F", "/dev/null", "-S"]).arg(&self.socket).args([
                "-T",
                "-oBatchMode=yes",
                "-oProxyCommand=false",
                "--",
                &self.host,
            ]);
            let (child, socket) = relay::start(cmd, spec)?;
            let rule = format!("{socket}:{}", spec.local_addr());
            self.control("forward", Some(("-R", &rule)))?;
            return Ok(Link {
                rule,
                child: Some(child),
            });
        }
        let remote = std::net::SocketAddr::new(loopback(spec.ipv6), spec.remote);
        let rule = format!("{}:{remote}", spec.local_addr());
        if self.master.is_some() {
            if let Err(e) = self.control("forward", Some(("-L", &rule))) {
                available(spec)?;
                return Err(e);
            }
            return Ok(Link { rule, child: None });
        }
        // Older clients lack independent add/cancel. Only this child owns its mapping.
        inspect(&self.host)?;
        let mut child = Process(
            ssh()
                .args(["-N", "-S", "none", "-L", &rule, "--", &self.host])
                .stdin(Stdio::null())
                .spawn()?,
        );
        let deadline = Instant::now() + Duration::from_secs(9);
        while child.alive() && Instant::now() < deadline {
            if owns(child.0.id(), spec)? {
                return Ok(Link {
                    rule,
                    child: Some(child),
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        available(spec)?;
        Err(error("ssh_unavailable", "failed to start an owned forward"))
    }

    pub fn verify(&mut self, spec: &Spec, link: &mut Link) -> Result<()> {
        if !self.alive() || !link.alive() {
            return Err(error("not_active", "connection dropped"));
        }
        if !spec.reverse {
            let owner = self.master.as_ref().or(link.child.as_ref());
            if !owns(
                owner
                    .ok_or_else(|| error("not_active", "missing SSH owner"))?
                    .0
                    .id(),
                spec,
            )? {
                return Err(error(
                    "ownership_unknown",
                    "the listener is not owned by this SSH forward",
                ));
            }
        }
        Ok(())
    }

    pub fn cancel(&self, spec: &Spec, link: &Link) -> Result<()> {
        if self.master.is_some() {
            self.control(
                "cancel",
                Some((if spec.reverse { "-R" } else { "-L" }, &link.rule)),
            )?;
        }
        Ok(())
    }
}

pub(super) fn available(spec: &Spec) -> Result<()> {
    match TcpListener::bind(spec.local_addr()) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Err(error(
            "port_in_use",
            format!("{} is already in use", spec.local_addr()),
        )),
        Err(e) => Err(e.into()),
    }
}
