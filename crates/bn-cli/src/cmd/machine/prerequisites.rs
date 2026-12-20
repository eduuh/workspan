use super::{
    maintenance::{unattended::Unattended, Preferences},
    report::Reason,
    tunnels,
};
use crate::Config;
use bn_core::runner::CommandRunner;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) mod provision;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Platform {
    Linux,
    Mac,
    Wsl,
    Other,
}

impl Platform {
    pub(super) fn current() -> Self {
        match std::env::consts::OS {
            "macos" => Self::Mac,
            "linux"
                if std::env::var_os("WSL_DISTRO_NAME").is_some()
                    || std::fs::read_to_string("/proc/sys/kernel/osrelease")
                        .is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft")) =>
            {
                Self::Wsl
            }
            "linux" => Self::Linux,
            _ => Self::Other,
        }
    }

    fn scheduler(self, runner: &dyn CommandRunner, enabled: bool, lan: Option<u16>) -> Vec<String> {
        let run = |program: &str, args: &[&str]| {
            runner.run_with_timeout(program, args, Duration::from_secs(4))
        };
        let mut notes = Vec::new();
        if !enabled {
            notes.push(
                "scheduled maintenance disabled here; tmux can still run the watchdog".into(),
            );
        } else {
            match self {
                Self::Linux | Self::Wsl => {
                    if !run(
                        "systemctl",
                        &["--user", "is-active", "bn-machine-maintain.timer"],
                    )
                    .success
                    {
                        notes.push("user timer inactive or systemd unavailable; check `workspan cron register`".into());
                    }
                    if run("loginctl", &["show-user", "--property=Linger", "--value"])
                        .ok_stdout()
                        .as_deref()
                        == Some("no")
                    {
                        notes.push("to run unattended after logout, enable linger for your user with `loginctl enable-linger`".into());
                    }
                }
                Self::Mac => {
                    let loaded = run("id", &["-u"])
                        .ok_stdout()
                        .and_then(|s| s.parse::<u32>().ok())
                        .is_some_and(|uid| {
                            run(
                                "launchctl",
                                &["print", &format!("gui/{uid}/com.bn.machine-maintain")],
                            )
                            .success
                        });
                    if !loaded {
                        notes.push("launchd agent not loaded; run `workspan cron register` in a signed-in macOS session".into());
                    }
                }
                Self::Other => {
                    notes.push("use Linux, macOS or WSL for scheduled maintenance".into())
                }
            }
        }
        if self == Self::Wsl {
            notes.push("WSL keeper is opt-in: `workspan machine wsl status` and `workspan machine wsl install --dry-run`".into());
            if let Some(port) = lan {
                if run("wslinfo", &["--networking-mode"])
                    .ok_stdout()
                    .as_deref()
                    != Some("mirrored")
                {
                    notes.push("WSL LAN hosting needs mirrored networking in .wslconfig; check `wslinfo --networking-mode`".into());
                }
                notes.push(format!(
                    "check the Windows Hyper-V firewall for inbound TCP {port} from your LAN"
                ));
            }
        }
        notes
    }
}

pub(super) fn executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file()
}

pub(super) fn find(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join(name))
        .find(|p| executable(p))
}

fn login_args() -> &'static [&'static str] {
    if std::env::var("BN_TUNNEL_LOGIN").as_deref() == Ok("microsoft") {
        &["user", "login", "-d"]
    } else {
        &["user", "login", "-g", "-d"]
    }
}

pub(super) fn login_command() -> String {
    format!("devtunnel {}", login_args().join(" "))
}

#[derive(Default)]
pub(super) struct Checks {
    needs: Vec<String>,
    notes: Vec<String>,
    account: Option<String>,
    pub github: Option<String>,
    pub issue: Option<Reason>,
    missing: Vec<&'static str>,
}

impl Checks {
    pub fn describe(&self) -> String {
        self.needs
            .iter()
            .map(|s| format!("\n  needs: {s}"))
            .chain(self.notes.iter().map(|s| format!("\n  note: {s}")))
            .collect()
    }

    pub fn account(&self) -> io::Result<&str> {
        if !self.needs.is_empty() {
            return Err(io::Error::other(format!(
                "machine setup incomplete:{}",
                self.describe()
            )));
        }
        self.account
            .as_deref()
            .ok_or_else(|| io::Error::other("Dev Tunnels login not checked"))
    }

    fn dependencies(
        &mut self,
        platform: Platform,
        host: bool,
        lan: bool,
        available: impl Fn(&str) -> bool,
    ) {
        let mut required = vec!["git", "tmux", "ssh", "id"];
        if host {
            required.extend(["sshd", "ssh-keygen", "curl"]);
        }
        if !available("devtunnel") {
            self.missing.push("devtunnel");
            let help = match platform {
                Platform::Mac => {
                    "install the Dev Tunnels CLI for macOS and expose it on PATH or in ~/bin"
                }
                _ => "install the Dev Tunnels CLI for Linux and expose it on PATH or in ~/bin",
            };
            self.needs.push(format!("devtunnel missing; {help}"));
        }
        for command in required {
            if !available(command) {
                self.missing.push(command);
                let advice = match (platform, command) {
                    (Platform::Mac, "sshd") => {
                        "check /usr/sbin/sshd or install OpenSSH with Homebrew"
                    }
                    (Platform::Mac, "tmux") => "brew install tmux",
                    (_, "sshd") => "install openssh-server or choose --connect-only",
                    (_, "ssh" | "ssh-keygen") => "install the OpenSSH client tools",
                    _ => "install it with your package manager and check PATH",
                };
                self.needs.push(format!("{command} missing; {advice}"));
            }
        }
        if !available("nc") {
            self.missing.push("nc");
            self.notes.push("install nc for automatic LAN routing; authenticated tunnel fallback remains available".into());
        }
        if host && lan && matches!(platform, Platform::Linux | Platform::Wsl) && !available("ip") {
            self.missing.push("ip");
            self.needs
                .push("install iproute2 for LAN address discovery".into());
        }
    }
}

pub(super) fn inspect(cfg: &Config, prefs: &Preferences, offline: bool) -> Checks {
    let mut checks = Checks::default();
    let platform = Platform::current();
    let client = tunnels::Client::new();
    let has_cli = if Path::new(&client.path).is_absolute() {
        executable(Path::new(&client.path))
    } else {
        find("devtunnel").is_some()
    };
    checks.dependencies(platform, prefs.host, prefs.lan, |command| match command {
        "sshd" => tunnels::sshd_available(),
        "devtunnel" => has_cli,
        other => find(other).is_some(),
    });
    if std::env::var_os("BN_TUNNEL_KEY")
        .is_some_and(|key| !key.is_empty() && !Path::new(&key).is_file())
    {
        checks
            .needs
            .push("BN_TUNNEL_KEY must point to an existing SSH identity".into());
    }
    if offline {
        checks.notes.push(format!(
            "login not checked; sign in on the same account on every host with `{}`",
            login_command()
        ));
        if !has_cli && platform != Platform::Mac {
            checks
                .notes
                .push("automatic CLI installation requires a trusted BN_TUNNEL_SHA256".into());
        }
        if prefs.host {
            if find("gh").is_none() && !tunnels::github_configured() {
                checks.missing.push("gh");
            }
            checks.notes.push(
                "hosting requires a trusted GitHub account (BN_TUNNEL_GITHUB_USER or gh)".into(),
            );
        }
        return checks;
    }
    if has_cli {
        match client.account() {
            Ok(account)
                if prefs
                    .account
                    .as_ref()
                    .is_some_and(|prior| prior != &account) =>
            {
                checks.issue = Some(Reason::Account);
                checks.needs.push(
                    "Dev Tunnels signed in under a different account; existing routes preserved"
                        .into(),
                )
            }
            Ok(account) => checks.account = Some(account),
            Err(e) => {
                if e.kind() == io::ErrorKind::PermissionDenied {
                    checks.issue = Some(Reason::SignedOut);
                }
                checks.needs.push(e.to_string());
            }
        }
    }
    if prefs.host {
        match tunnels::github_account(&Unattended) {
            Ok(user) => checks.github = Some(user),
            Err(e) => checks.needs.push(e.to_string()),
        }
    }
    checks.notes.extend(platform.scheduler(
        &Unattended,
        cfg.cron_enabled_here() && cfg.job_allowed_here("machine-maintain"),
        (prefs.host && prefs.lan).then_some(prefs.port),
    ));
    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::runner::FakeRunner;

    #[test]
    fn platform_checks_distinguish_linger_launchd_and_wsl_networking() {
        let linux = FakeRunner::new()
            .on(
                "systemctl",
                &["--user", "is-active", "bn-machine-maintain.timer"],
                "active",
            )
            .on(
                "loginctl",
                &["show-user", "--property=Linger", "--value"],
                "no",
            );
        let notes = Platform::Linux.scheduler(&linux, true, None).join(" ");
        assert!(notes.contains("enable-linger") && !notes.contains("inactive"));
        let mac = FakeRunner::new().on("id", &["-u"], "501").on(
            "launchctl",
            &["print", "gui/501/com.bn.machine-maintain"],
            "loaded",
        );
        assert!(Platform::Mac.scheduler(&mac, true, None).is_empty());
        let wsl = FakeRunner::new().on("wslinfo", &["--networking-mode"], "nat");
        let notes = Platform::Wsl.scheduler(&wsl, false, Some(2345)).join(" ");
        assert!(notes.contains("mirrored") && notes.contains("2345"));
        assert!(!Platform::Wsl
            .scheduler(&wsl, true, None)
            .join(" ")
            .contains("firewall"));
    }
}
