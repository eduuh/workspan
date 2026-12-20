use super::{mesh, settings};
use crate::Config;
use bn_core::util::now_epoch_secs;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

mod notes;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Role {
    Off,
    Client,
    Host,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    Healthy,
    Prerequisites,
    SignedOut,
    Account,
    Service,
    NoSshd,
    Listener,
    Relay,
    Throttled,
    Watchdog,
}

impl Reason {
    fn message(self) -> &'static str {
        match self {
            Self::Healthy => "",
            Self::Prerequisites => "setup incomplete; run workspan machine setup --check",
            Self::SignedOut => "devtunnel is signed out",
            Self::Account => "Dev Tunnels account changed or unconfirmed",
            Self::Service => "Dev Tunnels unavailable or repair failed",
            Self::NoSshd => "not hosting: no sshd",
            Self::Listener => "owned sshd is not listening",
            Self::Relay => "no active host connection",
            Self::Throttled => "Dev Tunnels rate limited; waiting to retry",
            Self::Watchdog => "tmux watchdog unavailable",
        }
    }

    fn parse(text: &str) -> Self {
        use Reason::*;
        [
            Healthy,
            Prerequisites,
            SignedOut,
            Account,
            Service,
            NoSshd,
            Listener,
            Relay,
            Throttled,
            Watchdog,
        ]
        .into_iter()
        .find(|reason| reason.message() == text)
        .unwrap_or_else(|| {
            // Old report bodies included arbitrary subprocess output.
            if text.contains("signed out") {
                SignedOut
            } else if text.contains("sshd") {
                Listener
            } else {
                Service
            }
        })
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct Report {
    at: i64,
    role: Role,
    host: Option<bool>,
    reason: Reason,
}

impl Report {
    pub fn new(enabled: bool, host: Option<bool>, reason: Reason) -> Self {
        let role = if !enabled {
            Role::Off
        } else if host.is_some() {
            Role::Host
        } else {
            Role::Client
        };
        Self {
            at: now_epoch_secs(),
            role,
            host,
            reason,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let field = |key: &str| text.lines().find_map(|line| line.strip_prefix(key));
        let at = field("at=")?.parse().ok()?;
        let role = match field("role=")? {
            "off" => Role::Off,
            "host" => Role::Host,
            "client" => Role::Client,
            _ => return None,
        };
        let host = match field("host=")? {
            "ok" => Some(true),
            "down" => Some(false),
            "" => None,
            _ => return None,
        };
        Some(Self {
            at,
            role,
            host,
            reason: Reason::parse(field("reason=")?),
        })
    }

    fn text(&self) -> String {
        let role = match self.role {
            Role::Off => "off",
            Role::Host => "host",
            Role::Client => "client",
        };
        let host = match self.host {
            Some(true) => "ok",
            Some(false) => "down",
            None => "",
        };
        format!(
            "at={}\nrole={role}\nhost={host}\nreason={}\n",
            self.at,
            self.reason.message()
        )
    }

    pub fn summary(&self) -> Option<String> {
        let age = now_epoch_secs().saturating_sub(self.at);
        if age < 0 {
            return Some("report timestamp in the future; check the peer clock".into());
        }
        if age > 1500 {
            return Some(format!(
                "last report {}m ago; peer or watchdog may be offline",
                age / 60
            ));
        }
        if self.role == Role::Off {
            return Some("hosting is disabled on this machine".into());
        }
        if self.reason != Reason::Healthy {
            return Some(self.reason.message().into());
        }
        if self.host == Some(false) {
            return Some(Reason::Relay.message().into());
        }
        None
    }

    fn changed_or_due(&self, prior: &Self) -> bool {
        (prior.role, prior.host, prior.reason) != (self.role, self.host, self.reason)
            || !(0..900).contains(&self.at.saturating_sub(prior.at))
    }

    fn due(&self, path: &Path) -> io::Result<bool> {
        if path.is_symlink() {
            return Err(io::Error::other("refusing a linked machine report"));
        }
        let old = settings::read(path)?;
        if !old.is_empty() {
            let prior = Self::parse(&old).ok_or_else(|| {
                io::Error::other("refusing to replace an unrecognized machine report")
            })?;
            return Ok(self.changed_or_due(&prior));
        }
        Ok(true)
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if self.due(path)? {
            settings::write(path, &self.text())?;
        }
        Ok(())
    }

    pub fn publish(&self) -> io::Result<()> {
        self.save(&mesh::cache("tunnel-report"))
    }

    pub fn share(&self, cfg: &Config, name: &str) {
        notes::share(cfg, name, self);
    }

    pub fn cache_peer(&self, name: &str) -> io::Result<()> {
        if self.at <= 0
            || self.at > now_epoch_secs()
            || self.role == Role::Host && self.host.is_none()
        {
            return Err(io::Error::other("invalid host report"));
        }
        self.save(&peer_path(name)?)
    }
}

fn peer_path(name: &str) -> io::Result<PathBuf> {
    if !settings::valid_name(name, 63) {
        return Err(io::Error::other("invalid peer name"));
    }
    Ok(mesh::cache(&format!(
        "tunnel-reports/{}",
        name.to_ascii_lowercase()
    )))
}

pub(super) fn local() -> Option<Report> {
    Report::parse(&settings::read(&mesh::cache("tunnel-report")).ok()?)
}

pub(super) fn has_destination(cfg: &Config) -> bool {
    notes::available(cfg)
}

pub(super) fn publication(cfg: &Config, name: &str, enabled: bool) -> String {
    if !enabled {
        return "off (bn.tunnelReports)".into();
    }
    notes::status(cfg, name)
}

pub(super) fn peer(cfg: &Config, name: &str) -> Option<String> {
    let cached = settings::read(&peer_path(name).ok()?)
        .ok()
        .and_then(|s| Report::parse(&s));
    let prior = notes::cached(cfg, name);
    cached
        .into_iter()
        .chain(prior)
        .max_by_key(|r| r.at)?
        .summary()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_throttle_unchanged_heartbeats_but_publish_failures_and_clock_recovery() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().join("tunnel-report");
        let mut report = Report::new(true, Some(true), Reason::Healthy);
        report.save(&path).unwrap();
        let first = settings::read(&path).unwrap();
        report.at += 60;
        report.save(&path).unwrap();
        assert_eq!(settings::read(&path).unwrap(), first);
        report.reason = Reason::SignedOut;
        report.save(&path).unwrap();
        assert!(settings::read(&path).unwrap().contains("signed out"));
        report.at -= 60;
        report.save(&path).unwrap();
        assert_eq!(settings::read(&path).unwrap(), report.text());
        let legacy = first.replace("reason=", "reason=untrusted command output");
        assert!(!Report::parse(&legacy).unwrap().text().contains("untrusted"));
    }
}
