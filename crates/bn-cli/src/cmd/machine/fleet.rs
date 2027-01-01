use super::join::{self, Reply, Request};
use crate::{fail_json, json_ok, Config};
use bn_core::worker::transport::{RealSshRunner, SshRun};
use bn_core::{events, pool, tmux};
use serde::{Deserialize, Serialize};
use std::io::{Error, Result};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot {
    version: String,
    revision: String,
    pool: Option<Pool>,
    building: bool,
    last_build: Option<Build>,
    windows: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Pool {
    total: usize,
    warm: usize,
    leased: usize,
}

#[derive(Serialize, Deserialize)]
struct Build {
    ts: i64,
    exit_code: i32,
}

pub(crate) fn valid_repo(repo: &str) -> bool {
    !matches!(repo, "" | "." | "..")
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

pub(super) fn snapshot(cfg: &Config, repo: &str) -> Result<Snapshot> {
    if !valid_repo(repo) {
        return Err(Error::other("expected a repository name"));
    }
    let pool = pool::pool_dir(cfg, repo).is_dir().then(|| {
        let p = pool::pool_status(cfg, repo);
        Pool {
            total: p.total,
            warm: p.warm,
            leased: p.leased,
        }
    });
    let jobs = ["pool-build", "pool-build-remote"];
    let runs = events::last_runs();
    let last_build = jobs
        .iter()
        .filter_map(|name| runs.get(*name))
        .max_by_key(|r| r.ts)
        .map(|r| Build {
            ts: r.ts,
            exit_code: r.exit_code,
        });
    let mut windows = tmux::tmux_raw(&[
        "list-windows",
        "-a",
        "-F",
        "#{session_name}:#{window_name}\t#{@bn_agent}",
    ])
    .unwrap_or_default()
    .lines()
    .filter_map(|row| {
        let (target, state) = row.split_once('\t')?;
        (!state.is_empty() || target.contains(":app-") || target.contains(":debug-"))
            .then(|| target.to_string())
    })
    .collect::<Vec<_>>();
    windows.extend(compute_windows(&bn_core::worker::registry_path(), repo));
    Ok(Snapshot {
        version: env!("BN_VERSION").into(),
        revision: env!("BN_GIT_SHA").into(),
        pool,
        building: events::running_jobs()
            .iter()
            .any(|job| jobs.contains(&job.as_str())),
        last_build,
        windows,
    })
}

// Native apps and compute jobs run on the orch tmux server, so the window listing above misses
// them. Read-only: a peer without a worker registry has none.
fn compute_windows(db: &Path, repo: &str) -> Vec<String> {
    let mut found = Vec::new();
    if !db.is_file() {
        return found;
    }
    if db.with_extension("apps").join(format!("{repo}.json")).is_file() {
        found.push(format!("app:{repo}"));
    }
    let attempts = bn_core::worker::registry::Registry::open(db)
        .and_then(|reg| reg.list())
        .unwrap_or_default();
    for attempt in attempts {
        let active = matches!(
            attempt.state,
            bn_core::worker::registry::AttemptState::Queued
                | bn_core::worker::registry::AttemptState::Running
        );
        match attempt.attempt_id.strip_prefix("compute-") {
            Some(id) if active && !id.starts_with("app-") => found.push(format!("compute:{id}")),
            _ => {}
        }
    }
    found
}

fn hosts() -> Vec<String> {
    let config =
        std::fs::read_to_string(crate::connect::ssh_dir().join("config")).unwrap_or_default();
    crate::cmd::agent::mesh::tunnel_hosts_in(&config, &[])
}

fn ask(host: &str, request: Request) -> Result<Reply> {
    match join::call(host, None, request, &RealSshRunner)? {
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => serde_json::from_str(&stdout).map_err(|_| Error::other("invalid mesh-v1 reply")),
        SshRun::Spawned {
            status: None | Some(255),
            ..
        }
        | SshRun::SpawnFailed(_) => Err(Error::other("unreachable")),
        _ => Err(Error::other("peer does not support this mesh-v1 request")),
    }
}

fn summary(snapshot: &Snapshot) -> String {
    let pool = snapshot.pool.as_ref().map_or_else(
        || "no pool".to_owned(),
        |p| format!("{}/{} warm, {} leased", p.warm, p.total, p.leased),
    );
    let build = snapshot.last_build.as_ref().map_or_else(
        || "no pool build".to_owned(),
        |run| {
            let age = crate::cmd::cron::ago(
                bn_core::util::now_epoch_secs()
                    .saturating_sub(run.ts)
                    .max(0),
            );
            format!("last build: exit {} {age} ago", run.exit_code)
        },
    );
    let running = if snapshot.building { "building; " } else { "" };
    format!(
        "{} ({})  {pool}  {running}{build}  {}",
        snapshot.version,
        snapshot.revision,
        snapshot.windows.join(" ")
    )
    .replace(char::is_control, "")
}

pub(crate) fn show(cfg: &Config, repo: Option<String>, json: bool) {
    let repo = repo
        .or_else(|| std::env::var("BN_FLEET_REPO").ok())
        .unwrap_or_default();
    let local = snapshot(cfg, &repo)
        .unwrap_or_else(|e| fail_json(json, "machine-fleet", "repo", &e.to_string()));
    let mut rows = vec![(cfg.machine().to_owned(), Ok(local))];
    std::thread::scope(|scope| {
        let mut queries = Vec::new();
        for host in hosts() {
            let request = Request::Fleet { repo: repo.clone() };
            queries.push(scope.spawn(move || {
                let result = ask(&host, request).and_then(|reply| match reply {
                    Reply::Fleet(status) => Ok(status),
                    _ => Err(Error::other("unexpected fleet response")),
                });
                (host, result)
            }));
        }
        for query in queries {
            if let Ok(row) = query.join() {
                rows.push(row);
            }
        }
    });
    if json {
        let machines: Vec<_> = rows
            .iter()
            .map(|(host, status)| match status {
                Ok(s) => serde_json::json!({"host":host,"status":s}),
                Err(e) => serde_json::json!({"host":host,"error":e.to_string()}),
            })
            .collect();
        json_ok(
            "machine-fleet",
            serde_json::json!({"repo":repo,"machines":machines}),
        );
    } else {
        for (host, status) in rows {
            println!(
                "{host:<18} {}",
                status
                    .as_ref()
                    .map(summary)
                    .unwrap_or_else(|e| e.to_string())
            );
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Upgrade {
    directory: PathBuf,
    manifest_sha256: String,
    revision: String,
    apply: bool,
}

impl Upgrade {
    fn validate(&self) -> Result<()> {
        if !self.directory.is_absolute()
            || self.revision.len() != 40
            || self.manifest_sha256.len() != 64
            || !self
                .revision
                .bytes()
                .chain(self.manifest_sha256.bytes())
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::other(
                "expected an absolute peer directory, full commit and manifest SHA-256",
            ));
        }
        Ok(())
    }

    pub(super) fn run(&self) -> Result<String> {
        self.validate()?;
        #[cfg(unix)]
        return crate::cmd::release_install::upgrade(
            &bn_core::resolver::bn_home(),
            &self.directory,
            &self.manifest_sha256,
            &self.revision,
            self.apply,
        );
        #[cfg(not(unix))]
        Err(Error::other("verified upgrades require a Unix peer"))
    }
}

pub(crate) fn upgrade(
    host: &str,
    directory: PathBuf,
    manifest_sha256: String,
    revision: String,
    apply: bool,
    json: bool,
) {
    if !hosts().iter().any(|h| h == host) {
        fail_json(
            json,
            "machine-upgrade",
            "host",
            "expected a managed mesh host",
        );
    }
    let request = Upgrade {
        directory,
        manifest_sha256,
        revision,
        apply,
    };
    request
        .validate()
        .unwrap_or_else(|e| fail_json(json, "machine-upgrade", "request", &e.to_string()));
    let message = match ask(host, Request::Upgrade(request)) {
        Ok(Reply::Upgrade(Ok(message))) => message,
        Ok(Reply::Upgrade(Err(e))) => fail_json(json, "machine-upgrade", "refused", &e),
        _ if apply => fail_json(
            json,
            "machine-upgrade",
            "unknown",
            "upgrade unconfirmed; preview again to reconcile before retrying",
        ),
        Err(e) => fail_json(json, "machine-upgrade", "peer", &e.to_string()),
        _ => fail_json(
            json,
            "machine-upgrade",
            "peer",
            "unexpected upgrade response",
        ),
    };
    if json {
        json_ok(
            "machine-upgrade",
            serde_json::json!({"host":host,"message":message}),
        );
    } else {
        println!("{host}: {}", message.replace(char::is_control, ""));
    }
}

#[cfg(test)]
mod tests {
    use super::compute_windows;
    use bn_core::worker::registry::{AdmissionRequest, Registry};

    #[test]
    fn fleet_lists_native_apps_and_active_compute_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("registry.db");
        assert!(compute_windows(&db, "repo").is_empty());
        let mut reg = Registry::open(&db).unwrap();
        for id in ["compute-build-1", "compute-app-1", "agent-1"] {
            let request = AdmissionRequest {
                attempt_id: id.into(),
                tmux_session: id.into(),
                node: "node".into(),
                task: "task".into(),
                request_id: id.into(),
                memory_estimate_mb: 1,
            };
            reg.admit(&request, &|| Some(4096), &|_, _| false).unwrap();
        }
        std::fs::create_dir(db.with_extension("apps")).unwrap();
        std::fs::write(db.with_extension("apps").join("repo.json"), "{}").unwrap();
        assert_eq!(
            compute_windows(&db, "repo"),
            ["app:repo", "compute:build-1"]
        );
        assert_eq!(compute_windows(&db, "other"), ["compute:build-1"]);
    }
}
