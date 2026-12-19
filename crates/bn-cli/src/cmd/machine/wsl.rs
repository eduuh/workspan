use super::{join, maintenance, settings};
use crate::{cli::machine_cmd::WslCmd, Config};
use bn_core::flock::{self, FlockOutcome, LockGuard};
use bn_core::tmux::{tmux_ok, tmux_try};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod tasks;
use tasks::{Registration, Task, Windows};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
enum Role {
    SignIn,
    Boot,
}

impl Role {
    fn selected(boot: bool) -> Self {
        if boot {
            Self::Boot
        } else {
            Self::SignIn
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::SignIn => "sign-in",
            Self::Boot => "boot",
        }
    }

    fn receipt(self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.json", self.label()))
    }

    fn ready(self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.ready", self.label()))
    }

    fn set_ready(self, dir: &Path, ready: bool) -> io::Result<()> {
        let path = self.ready(dir);
        if path.is_symlink() || (path.try_exists()? && settings::read(&path)? != "started") {
            return Err(io::Error::other(
                "unexpected keeper readiness file; inspect it first",
            ));
        }
        if ready {
            settings::write(&path, "started")?;
        } else if path.try_exists()? {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

const ROLES: [Role; 2] = [Role::SignIn, Role::Boot];

fn preview(action: &WslCmd, distro: &str) -> Option<String> {
    let plan = match action {
        WslCmd::Install { dry_run: true } => {
            "register and start a Windows sign-in task (interactive token, retry every five minutes)"
        }
        WslCmd::Boot { dry_run: true } => {
            "register and start a separate Windows boot task (S4U, elevated registration required)"
        }
        WslCmd::Remove { dry_run: true, boot: false } => "remove only the receipt-matched sign-in task",
        WslCmd::Remove { dry_run: true, boot: true } => "remove only the receipt-matched boot task",
        _ => return None,
    };
    Some(format!(
        "WSL {distro}: would {plan}; no power settings changed"
    ))
}

fn running(dir: &Path) -> io::Result<bool> {
    let file = match std::fs::File::open(dir.join("keeper.lock")) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match flock::try_lock(&file) {
        FlockOutcome::Held => Ok(true),
        FlockOutcome::Acquired => Ok(false),
        FlockOutcome::Failed(e) => Err(io::Error::other(e)),
    }
}

fn status(dir: &Path, distro: &str) -> io::Result<String> {
    let scheduler = Windows(dir);
    let mut summary = format!(
        "WSL {distro}: keeper {}",
        if running(dir)? { "running" } else { "stopped" }
    );
    for role in ROLES {
        let task = Task::current(distro.to_string(), role)?;
        let registration = Registration {
            task,
            dir,
            scheduler: &scheduler,
        };
        let state = match registration.registered() {
            Ok(true) => "registered".to_string(),
            Ok(false) => "not registered locally".to_string(),
            Err(e) => format!("unverified ({e})"),
        };
        summary.push_str(&format!("; {}: {state}", role.label()));
    }
    Ok(summary)
}

fn activate(reg: &Registration, created: bool) -> io::Result<()> {
    if !created && running(reg.dir)? {
        return Ok(());
    }
    reg.task.role.set_ready(reg.dir, false)?;
    let ready = reg.task.role.ready(reg.dir);
    reg.start()?;
    // /Run only means Windows queued the action. In particular, an S4U
    // registration can succeed on a machine that will never launch it.
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        if ready.is_file() && running(reg.dir)? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(io::Error::other(
        "Windows did not start the keeper; check WSL interop, tmux and S4U support",
    ))
}

fn change(dir: &Path, distro: String, role: Role, remove: bool) -> io::Result<String> {
    let task = Task::current(distro, role)?;
    let _guard = settings::lock(dir)?;
    let scheduler = Windows(dir);
    let reg = Registration {
        task,
        dir,
        scheduler: &scheduler,
    };
    let label = role.label();
    if remove {
        let message = if reg.remove()? {
            role.set_ready(dir, false)?;
            "removed"
        } else {
            "not registered locally"
        };
        return Ok(format!("WSL {label} task: {message}"));
    }
    let created = reg.install()?;
    if let Err(e) = activate(&reg, created) {
        if created {
            reg.remove().map_err(|rollback| {
                io::Error::other(format!("{e}; failed to roll back: {rollback}"))
            })?;
        }
        return Err(e);
    }
    Ok(format!("WSL {label} task registered; keeper running"))
}

fn main_session() -> io::Result<()> {
    if !tmux_ok(&["has-session", "-t", "=main"]) {
        tmux_try(&["new-session", "-d", "-s", "main"]).map_err(io::Error::other)?;
    }
    Ok(())
}

fn keeper(cfg: &Config, dir: &Path, role: Role, distro: &str) -> io::Result<String> {
    let user = join::username()?;
    if !tasks::active(dir, role, distro, &user)? {
        return Err(io::Error::other(
            "no active Workspan registration for this keeper",
        ));
    }
    let file = flock::open_lock_file(&dir.join("keeper.lock")).map_err(io::Error::other)?;
    let _keeper = match flock::try_lock(&file) {
        FlockOutcome::Acquired => LockGuard::new(file),
        FlockOutcome::Held => {
            role.set_ready(dir, true)?;
            return Ok("WSL keeper already running".into());
        }
        FlockOutcome::Failed(e) => return Err(io::Error::other(e)),
    };
    main_session()?;
    role.set_ready(dir, true)?;
    // Give the user's normal tmux restore a chance before creating workspan-tunnels.
    let mut next = Instant::now() + Duration::from_secs(60);
    while ROLES
        .iter()
        .any(|&role| tasks::active(dir, role, distro, &user).unwrap_or(false))
    {
        if Instant::now() >= next {
            if let Err(e) = main_session().and_then(|_| maintenance::maintain(cfg, false, false)) {
                eprintln!("WSL keeper: {e}");
            }
            next = Instant::now() + Duration::from_secs(300);
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    Ok("WSL keeper stopped; no registrations remain".into())
}

pub(super) fn run(cfg: &Config, action: WslCmd) -> io::Result<String> {
    let current = std::env::var("WSL_DISTRO_NAME").unwrap_or_default();
    let distro = std::env::var("BN_WSL_DISTRO")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| current.clone());
    if !distro.is_empty()
        && (!join::valid_user(&distro) || distro.starts_with('.') || distro.len() > 64)
    {
        return Err(io::Error::other("invalid WSL distribution name"));
    }
    if let Some(plan) = preview(
        &action,
        if distro.is_empty() {
            "(current distro)"
        } else {
            &distro
        },
    ) {
        return Ok(plan);
    }
    if current.is_empty()
        || !std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
    {
        if matches!(action, WslCmd::Status) {
            return Ok("not running inside WSL".into());
        }
        return Err(io::Error::other(
            "run machine wsl from the distribution you want to keep alive",
        ));
    }
    if !current.eq_ignore_ascii_case(&distro) {
        return Err(io::Error::other(
            "BN_WSL_DISTRO must match the current distribution",
        ));
    }
    let dir = dirs::home_dir()
        .ok_or_else(|| io::Error::other("missing WSL home"))?
        .join(".config/bn/wsl");
    match action {
        WslCmd::Status => status(&dir, &current),
        WslCmd::Install { .. } => change(&dir, current, Role::SignIn, false),
        WslCmd::Boot { .. } => change(&dir, current, Role::Boot, false),
        WslCmd::Remove { boot, .. } => change(&dir, current, Role::selected(boot), true),
        WslCmd::Keeper { boot } => keeper(cfg, &dir, Role::selected(boot), &current),
    }
}
