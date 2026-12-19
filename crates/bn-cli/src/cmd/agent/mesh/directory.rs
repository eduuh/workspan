//! The mesh directory: which agents are live on which machine, and what each machine reports it
//! can take (`workspan worker status`), as of the last time every machine was asked.
//!
//! Asking every machine costs one ssh each and up to [`super::LIVE_DEADLINE`]. The tunnel watchdog
//! does it once a pass (`workspan agent live --mesh --fresh`), and every ask writes this file, so a
//! message or a `workspan agent live --mesh` usually reads it instead. It is a hint: the receiving
//! machine still decides, and a target that is not there sends the caller back to asking everyone.

use super::{agent_matches, ask_all, REMOTE_PATH};
use std::path::PathBuf;

/// Older than this, the directory is not trusted: two watchdog passes and some slack.
pub(crate) const FRESH_SECS: i64 = 150;

/// Separates the two answers in one machine's reply.
const SEP: &str = "--bn-worker--";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Entry {
    pub host: String,
    /// Whether the machine answered at all.
    pub reachable: bool,
    /// Its live agents (`workspan agent live --json` rows with a window).
    pub agents: Vec<serde_json::Value>,
    /// Its `workspan worker status --json` data: capacity and labels. `None` from a machine whose
    /// workspan has no such command.
    pub worker: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Directory {
    /// Unix seconds when the machines were asked.
    pub fetched_at: i64,
    pub entries: Vec<Entry>,
}

fn path() -> PathBuf {
    bn_core::resolver::state_dir().join("mesh-directory.json")
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What one machine runs: its live agents, then its worker status, in one ssh.
fn remote_command() -> String {
    format!(
        "{REMOTE_PATH} workspan agent live --json && {{ echo {SEP}; workspan worker status --json 2>/dev/null || true; }}"
    )
}

/// One machine's reply, split and parsed; `None` when the live half is not an envelope. Pure.
fn parse_reply(host: &str, reply: Option<&str>) -> Entry {
    let unreachable = Entry {
        host: host.to_string(),
        reachable: false,
        agents: Vec::new(),
        worker: None,
    };
    let Some(reply) = reply else {
        return unreachable;
    };
    let (live, worker) = match reply.split_once(&format!("\n{SEP}\n")) {
        Some((l, w)) => (l, Some(w)),
        None => (reply, None),
    };
    let Ok(live) = serde_json::from_str::<serde_json::Value>(live) else {
        return unreachable;
    };
    let agents = live["data"]["agents"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| r["has_window"].as_bool() == Some(true))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let worker = worker
        .and_then(|w| serde_json::from_str::<serde_json::Value>(w.trim()).ok())
        .map(|v| v["data"].clone())
        .filter(|d| !d.is_null());
    Entry {
        host: host.to_string(),
        reachable: true,
        agents,
        worker,
    }
}

impl Directory {
    /// The machines that have `target` live.
    pub(crate) fn hosts_with(&self, target: &str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.agents.iter().any(|a| agent_matches(a, target)))
            .map(|e| e.host.clone())
            .collect()
    }

    pub(crate) fn age_secs(&self) -> i64 {
        now() - self.fetched_at
    }

    /// Whether it lists exactly these machines (a machine added since would be missed).
    fn covers(&self, hosts: &[String]) -> bool {
        hosts.len() == self.entries.len()
            && hosts
                .iter()
                .all(|h| self.entries.iter().any(|e| e.host.eq_ignore_ascii_case(h)))
    }
}

/// Ask every machine at once, save the result, and return it.
pub(crate) fn sync(hosts: &[String]) -> Directory {
    let dir = Directory {
        fetched_at: now(),
        entries: ask_all(hosts, &remote_command())
            .into_iter()
            .map(|(h, reply)| parse_reply(&h, reply.as_deref()))
            .collect(),
    };
    save(&dir);
    dir
}

fn save(dir: &Directory) {
    let path = path();
    let tmp = path.with_extension("json.tmp");
    let Ok(body) = serde_json::to_string(dir) else {
        return;
    };
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// The saved directory, when it is fresh and lists exactly `hosts`.
pub(crate) fn load_fresh(hosts: &[String]) -> Option<Directory> {
    cached().filter(|dir| dir.covers(hosts))
}

/// Passive single-host views may use one entry even when the mesh has changed.
pub(crate) fn cached() -> Option<Directory> {
    let dir: Directory = serde_json::from_str(&std::fs::read_to_string(path()).ok()?).ok()?;
    (0..FRESH_SECS).contains(&dir.age_secs()).then_some(dir)
}

/// The fresh directory for `hosts`, or a new ask when there is none (or `fresh` is set).
pub(crate) fn current(hosts: &[String], fresh: bool) -> Directory {
    (!fresh)
        .then(|| load_fresh(hosts))
        .flatten()
        .unwrap_or_else(|| sync(hosts))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVE: &str = r#"{"v":1,"ok":true,"data":{"agents":[
        {"target":"bn:main","repo":"bn","branch":"main","has_window":true},
        {"target":"bn:done","repo":"bn","branch":"done","has_window":false}]}}"#;

    #[test]
    fn a_reply_carries_live_agents_and_worker_status() {
        let reply = format!("{LIVE}\n{SEP}\n{{\"v\":1,\"ok\":true,\"data\":{{\"node\":{{\"labels\":[\"os:linux\"]}}}}}}\n");
        let e = parse_reply("station", Some(&reply));
        assert!(e.reachable);
        assert_eq!(e.agents.len(), 1, "only agents with a window");
        assert_eq!(e.worker.unwrap()["node"]["labels"][0], "os:linux");
    }

    #[test]
    fn an_older_machine_without_worker_status_still_lists_its_agents() {
        let e = parse_reply("old", Some(&format!("{LIVE}\n{SEP}\n")));
        assert!(e.reachable && e.worker.is_none());
        assert_eq!(e.agents.len(), 1);
        let e = parse_reply("older", Some(LIVE));
        assert!(e.reachable && e.agents.len() == 1);
    }

    #[test]
    fn no_reply_or_garbage_is_unreachable() {
        assert!(!parse_reply("x", None).reachable);
        assert!(!parse_reply("x", Some("sh: workspan: not found")).reachable);
    }

    #[test]
    fn the_directory_finds_a_target_by_window_or_by_repo_and_branch() {
        let dir = Directory {
            fetched_at: now(),
            entries: vec![parse_reply("station", Some(LIVE)), parse_reply("mac", None)],
        };
        assert_eq!(dir.hosts_with("bn:main"), ["station"]);
        assert_eq!(dir.hosts_with("BN:MAIN"), ["station"]);
        assert!(dir.hosts_with("bn:done").is_empty());
        assert!(dir.covers(&["mac".into(), "station".into()]));
        assert!(
            !dir.covers(&["station".into()]),
            "mac is no longer a mesh host"
        );
        assert!(!dir.covers(&["station".into(), "mac".into(), "new".into()]));
    }
}
