use super::{find, inspect, login_args, Checks, Platform, Preferences, Reason};
use crate::cmd::machine::{report, settings, tunnels};
use crate::Config;
use std::collections::BTreeSet;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};

trait Console {
    fn approve(&self, question: &str) -> io::Result<bool>;
    fn run(&self, program: &str, args: &[&str]) -> io::Result<()>;
}

struct Terminal;

impl Console for Terminal {
    fn approve(&self, question: &str) -> io::Result<bool> {
        eprint!("{question} [y/N] ");
        io::stderr().flush()?;
        let mut response = String::new();
        io::stdin().read_line(&mut response)?;
        Ok(matches!(
            response.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        ))
    }

    fn run(&self, program: &str, args: &[&str]) -> io::Result<()> {
        // Login prompts go directly to the user's terminal, never to a
        // runner, log, report or the setup command's structured output.
        if !Command::new(program).args(args).status()?.success() {
            return Err(io::Error::other(format!(
                "{program} failed; retry `workspan machine setup --interactive`"
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Manager {
    Apt,
    Dnf,
    Pacman,
    Brew,
}

impl Manager {
    fn detect() -> Option<Self> {
        match Platform::current() {
            Platform::Mac => find("brew").map(|_| Self::Brew),
            Platform::Linux | Platform::Wsl => [
                ("apt-get", Self::Apt),
                ("dnf", Self::Dnf),
                ("pacman", Self::Pacman),
            ]
            .into_iter()
            .find_map(|(name, manager)| find(name).map(|_| manager)),
            Platform::Other => None,
        }
    }

    fn install(self, console: &dyn Console, missing: &[&str]) -> io::Result<()> {
        let mut packages = BTreeSet::new();
        for &tool in missing {
            let package = match (self, tool) {
                (_, "devtunnel") | (Self::Brew, "nc" | "id" | "ip") => continue,
                (Self::Brew | Self::Pacman, "ssh" | "sshd" | "ssh-keygen") => "openssh",
                (_, "sshd") => "openssh-server",
                (Self::Apt, "ssh" | "ssh-keygen") => "openssh-client",
                (Self::Dnf, "ssh" | "ssh-keygen") => "openssh-clients",
                (Self::Dnf, "nc") => "nmap-ncat",
                (Self::Pacman, "nc") => "openbsd-netcat",
                (_, "nc") => "netcat-openbsd",
                (Self::Dnf, "ip") => "iproute",
                (_, "ip") => "iproute2",
                (_, "id") => "coreutils",
                (Self::Pacman, "gh") => "github-cli",
                (_, "git" | "tmux" | "curl" | "gh") => tool,
                _ => continue,
            };
            packages.insert(package);
        }
        if packages.is_empty() {
            return Ok(());
        }
        let (program, mut args) = match self {
            Self::Apt => ("sudo", vec!["apt-get", "install", "--"]),
            Self::Dnf => ("sudo", vec!["dnf", "install", "--"]),
            Self::Pacman => ("sudo", vec!["pacman", "-S", "--needed", "--"]),
            Self::Brew => ("brew", vec!["install"]),
        };
        args.extend(packages);
        let warning = if missing.contains(&"sshd") {
            " Installing OpenSSH server may start the system SSH daemon."
        } else {
            ""
        };
        if console.approve(&format!("Run `{program} {}`?{warning}", args.join(" ")))? {
            console.run(program, &args)?;
        }
        Ok(())
    }
}

pub(in crate::cmd::machine) fn begin() -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || !io::stderr().is_terminal() {
        return Err(io::Error::other(
            "--interactive needs a terminal; use --dry-run or --check for unattended setup",
        ));
    }
    if find("git").is_none() {
        if let Some(manager) = Manager::detect() {
            manager.install(&Terminal, &["git"])?;
        }
        if find("git").is_none() {
            return Err(io::Error::other("install git before configuring the mesh"));
        }
    }
    Ok(())
}

fn install_verified(
    staged: tempfile::NamedTempFile,
    destination: &Path,
    digest: &str,
) -> io::Result<()> {
    let actual = bn_core::release::assets::sha256(staged.reopen()?)?;
    if !actual.eq_ignore_ascii_case(digest) {
        return Err(io::Error::other(
            "Dev Tunnels download failed SHA-256 verification; not installed",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
    }
    staged.as_file().sync_all()?;
    staged.persist_noclobber(destination).map_err(|e| e.error)?;
    Ok(())
}

fn install_cli(console: &dyn Console, manager: Option<Manager>) -> io::Result<()> {
    if manager == Some(Manager::Brew) {
        if console.approve("Install the Dev Tunnels CLI with Homebrew?")? {
            console.run("brew", &["install", "--cask", "devtunnel"])?;
        }
        return Ok(());
    }
    let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-x64-devtunnel",
        ("linux", "aarch64") => "linux-arm64-devtunnel",
        ("macos", "x86_64") => "osx-x64-devtunnel",
        ("macos", "aarch64") => "osx-arm64-devtunnel",
        _ => return Ok(()),
    };
    let Ok(digest) = std::env::var("BN_TUNNEL_SHA256") else {
        eprintln!("For a verified download, supply the trusted SHA-256 of {asset} in BN_TUNNEL_SHA256, or install devtunnel separately.");
        return Ok(());
    };
    if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other(
            "BN_TUNNEL_SHA256 must contain 64 hexadecimal digits",
        ));
    }
    if !console.approve(&format!(
        "Download {asset} from Microsoft, verify it and install it in ~/bin?"
    ))? {
        return Ok(());
    }
    let dir = dirs::home_dir()
        .ok_or_else(|| io::Error::other("missing home directory"))?
        .join("bin");
    settings::private_dir(&dir)?;
    let staged = tempfile::NamedTempFile::new_in(&dir)?;
    let url = format!("https://tunnelsassetsprod.blob.core.windows.net/cli/{asset}");
    let status = Command::new("curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--max-time",
            "120",
            &url,
        ])
        .stdin(Stdio::null())
        .stdout(staged.as_file().try_clone()?)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Dev Tunnels download failed"));
    }
    install_verified(staged, &dir.join("devtunnel"), &digest)
}

fn login(console: &dyn Console, checks: &Checks, cli: &str, github: bool) -> io::Result<bool> {
    if checks.issue == Some(Reason::Account) {
        return Ok(false);
    }
    let mut changed = false;
    if checks.issue == Some(Reason::SignedOut)
        && console.approve(
            "Sign in to Dev Tunnels with a device code using the same account as your peers?",
        )?
    {
        console.run(cli, login_args())?;
        changed = true;
    }
    if github
        && checks.github.is_none()
        && console.approve("Sign in to GitHub in your browser to choose the trusted SSH keys?")?
    {
        console.run(
            "gh",
            &[
                "auth",
                "login",
                "--hostname",
                "github.com",
                "--web",
                "--skip-ssh-key",
            ],
        )?;
        changed = true;
    }
    Ok(changed)
}

pub(in crate::cmd::machine) fn prepare(
    cfg: &Config,
    prefs: &mut Preferences,
) -> io::Result<Checks> {
    let manager = Manager::detect();
    let mut plan = inspect(cfg, prefs, true);
    if plan.missing.contains(&"devtunnel")
        && manager != Some(Manager::Brew)
        && std::env::var_os("BN_TUNNEL_SHA256").is_some()
        && find("curl").is_none()
    {
        plan.missing.push("curl");
    }
    if let Some(manager) = manager {
        manager.install(&Terminal, &plan.missing)?;
    }
    if plan.missing.contains(&"devtunnel") {
        install_cli(&Terminal, manager)?;
    }
    let mut checks = inspect(cfg, prefs, false);
    let github = prefs.host && !tunnels::github_configured() && find("gh").is_some();
    if login(&Terminal, &checks, &tunnels::Client::new().path, github)? {
        checks = inspect(cfg, prefs, false);
    }
    if checks.account().is_ok() && prefs.host {
        let scope = if prefs.lan {
            "LAN and authenticated Dev Tunnel"
        } else {
            "authenticated Dev Tunnel"
        };
        let account = checks
            .github
            .as_deref()
            .ok_or_else(|| io::Error::other("no trusted GitHub account"))?;
        if !Terminal.approve(&format!(
            "Authorize GitHub public SSH keys for {account} and host this machine via {scope}? No selects connect-only."
        ))? {
            prefs.host = false;
            checks.github = None;
        }
    }
    if checks.account().is_ok() && prefs.reports && report::has_destination(cfg) {
        prefs.reports = Terminal.approve(
            "Publish this machine's name, role and redacted health to the work-notes origin on change and every 15 minutes?",
        )?;
    }
    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fixture {
        consent: bool,
        calls: RefCell<Vec<String>>,
    }
    impl Console for Fixture {
        fn approve(&self, _: &str) -> io::Result<bool> {
            Ok(self.consent)
        }
        fn run(&self, program: &str, args: &[&str]) -> io::Result<()> {
            self.calls
                .borrow_mut()
                .push(format!("{program} {}", args.join(" ")));
            Ok(())
        }
    }

    #[test]
    fn provisioning_is_consent_gated_and_does_not_switch_an_existing_account() {
        let mut terminal = Fixture::default();
        let mut checks = Checks {
            issue: Some(Reason::SignedOut),
            ..Default::default()
        };
        Manager::Apt.install(&terminal, &["ssh", "tmux"]).unwrap();
        assert!(!login(&terminal, &checks, "devtunnel", true).unwrap());
        assert!(terminal.calls.borrow().is_empty());
        terminal.consent = true;
        Manager::Apt
            .install(&terminal, &["ssh", "ssh-keygen", "tmux"])
            .unwrap();
        assert!(login(&terminal, &checks, "devtunnel", false).unwrap());
        checks.issue = Some(Reason::Account);
        assert!(!login(&terminal, &checks, "devtunnel", true).unwrap());
        let calls = terminal.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], "sudo apt-get install -- openssh-client tmux");
        assert!(calls[1].starts_with("devtunnel user login "));
    }

    #[test]
    fn unverified_or_conflicting_cli_never_replaces_a_user_file() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let dest = dir.path().join("devtunnel");
        let staged = || {
            let mut file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            file.write_all(b"fixture").unwrap();
            file
        };
        assert!(install_verified(staged(), &dest, &"0".repeat(64)).is_err());
        assert!(!dest.exists());
        std::fs::write(&dest, "personal").unwrap();
        let digest = bn_core::release::assets::sha256(&b"fixture"[..]).unwrap();
        assert!(install_verified(staged(), &dest, &digest).is_err());
        assert_eq!(std::fs::read_to_string(dest).unwrap(), "personal");
    }
}
