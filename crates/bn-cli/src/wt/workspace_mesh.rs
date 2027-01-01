//! Workspaces across machines: `wt workspace create --repo <repo>[:<branch>]@<host>`.
//!
//! The workspace itself is `bn_wt::wt_pool::workspace`, which stays ssh-free. This layer only
//! carries it to other mesh machines, the way `agent launch --host` does: each remote host runs
//! the very same `workspan --json wt workspace …` verbs over the shared ssh connection. Once
//! created, every machine holds the full manifest and releases its own entries when GitHub says
//! every PR is finished, so nothing here is needed for cleanup.
use crate::cmd::agent::{mesh, safe_ssh_host, shared_ssh};
use bn_core::resolver::{machine_name, Config};
use bn_wt::wt_pool::workspace::{self, Entry, Workspace};
use bn_wt::wt::WorkspaceCmd;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::Stdio;

type Failure = (&'static str, String);

/// Set on every command one machine runs on another: that machine answers for its own part only.
/// Without it a status would bounce between machines forever, since each holds the full manifest.
const HERE_ONLY: &str = "BN_WORKSPACE_HERE_ONLY";

/// Split `repo[:branch]@host` into the spec this machine's workspace understands and the host.
fn split_host(spec: &str) -> (String, Option<String>) {
    match spec.rsplit_once('@') {
        Some((repo, host)) if !host.is_empty() => (repo.to_string(), Some(host.to_string())),
        _ => (spec.to_string(), None),
    }
}

fn is_here(host: &str) -> bool {
    host.eq_ignore_ascii_case(&machine_name())
}

/// Whether `action` needs another machine: a create naming a host, or a status/finish of a
/// workspace with an entry elsewhere. Everything else stays on the single-machine path.
pub(crate) fn handles(action: &WorkspaceCmd) -> bool {
    if std::env::var(HERE_ONLY).is_ok_and(|v| v == "1") {
        return false;
    }
    match action {
        WorkspaceCmd::Create { repos, .. } => repos.iter().any(|r| r.contains('@')),
        WorkspaceCmd::Status { name } | WorkspaceCmd::Finish { name, .. } => {
            workspace::load(name).is_some_and(|ws| ws.entries.iter().any(|e| !e.is_local()))
        }
        _ => false,
    }
}

pub(crate) fn dispatch(cfg: &Config, action: WorkspaceCmd) -> Result<Value, Failure> {
    match action {
        WorkspaceCmd::Create {
            name,
            repos,
            branch,
            base,
            task,
            cold,
            ..
        } => create(cfg, &name, &repos, branch.as_deref(), base.as_deref(), task.as_deref(), cold),
        WorkspaceCmd::Status { name } => status(&name),
        WorkspaceCmd::Finish { name, force } => finish(cfg, &name, force),
        _ => Err(("invalid", "not a cross-machine workspace verb".to_string())),
    }
}

/// `sh -c` on `host` running `workspan --json <args>`, with `stdin` piped in when given. Every
/// argument is single-quoted; the host must be a plain ssh alias.
fn on_host(host: &str, args: &[String], stdin: Option<&str>) -> Result<Value, Failure> {
    if !safe_ssh_host(host) {
        return Err(("invalid", format!("'{host}' is not an ssh host alias")));
    }
    let q = crate::wt::shq;
    let line = std::iter::once(format!("{HERE_ONLY}=1 workspan --json"))
        .chain(args.iter().map(|a| q(a)))
        .collect::<Vec<_>>()
        .join(" ");
    let script = format!("{} {line}", mesh::REMOTE_PATH);
    let mut child = shared_ssh(host, 15)
        .arg(format!("sh -c {}", q(&script)))
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ("unreachable", format!("{host}: could not run ssh: {e}")))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let _ = pipe.write_all(text.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| ("unreachable", format!("{host}: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let envelope = stdout
        .lines()
        .rev()
        .find_map(|l| serde_json::from_str::<Value>(l).ok());
    match envelope {
        Some(env) if env["ok"] == true => Ok(env["data"].clone()),
        Some(env) => Err((
            // Keep the one code a caller acts on; the rest read as a remote failure.
            if env["error"]["code"] == "missing_repo" {
                "missing_repo"
            } else {
                "remote_failed"
            },
            format!(
                "{host}: {}",
                env["error"]["message"].as_str().unwrap_or("failed")
            ),
        )),
        None if out.status.code() == Some(255) => Err((
            "unreachable",
            format!("{host}: could not reach it over ssh ({})", String::from_utf8_lossy(&out.stderr).trim()),
        )),
        None => Err((
            "remote_failed",
            format!(
                "{host}: no answer from workspan there (is it new enough for workspaces?) {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        )),
    }
}

/// `auto` becomes the machine the mesh chooses for the repo (one with it cloned and pooled).
fn resolve_auto(cfg: &Config, repo: &str) -> Result<Option<String>, Failure> {
    let repo_name = repo.split_once(':').map_or(repo, |(r, _)| r);
    match crate::cmd::agent::mesh::place::choose_machine(cfg, &[format!("pool:{repo_name}")], Some(repo_name)) {
        Ok(p) => {
            eprintln!("workspace: {repo_name} → {}", p.why);
            Ok(p.host)
        }
        Err(skipped) => Err((
            "no_machine",
            format!(
                "no machine can take {repo_name}: {}",
                skipped.iter().map(|(n, w)| format!("{n}: {w}")).collect::<Vec<_>>().join("; ")
            ),
        )),
    }
}

/// Hand back what one host leased in this call.
fn roll_back(cfg: &Config, host: Option<&str>, leased: &[String]) {
    for path in leased {
        match host {
            None => {
                let _ = workspace::return_json(cfg, Some(path.clone()), false, false);
            }
            Some(h) => {
                let _ = on_host(h, &["wt".into(), "pool".into(), "return".into(), "--".into(), path.clone()], None);
            }
        }
    }
}

fn leased_now(v: &Value) -> Vec<String> {
    v["leased_now"]
        .as_array()
        .map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn create(
    cfg: &Config,
    name: &str,
    repos: &[String],
    branch: Option<&str>,
    base: Option<&str>,
    task: Option<&str>,
    cold: bool,
) -> Result<Value, Failure> {
    if !workspace::valid_name(name) {
        return Err(("invalid", format!("workspace name '{name}' is not a plain name")));
    }
    let me = machine_name();
    // Host → its specs; `None` is this machine.
    let mut groups: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
    for raw in repos {
        let (spec, host) = split_host(raw);
        let host = match host.as_deref() {
            Some("auto") => resolve_auto(cfg, &spec)?,
            Some(h) if is_here(h) => None,
            Some(h) if !safe_ssh_host(h) => {
                return Err(("invalid", format!("'{h}' is not an ssh host alias")));
            }
            h => h.map(str::to_string),
        };
        groups.entry(host).or_default().push(spec);
    }

    let mut done: Vec<(Option<String>, Value)> = Vec::new();
    for (host, specs) in &groups {
        let result = match host {
            None => {
                let parsed: Vec<workspace::RepoSpec> =
                    specs.iter().map(|s| workspace::RepoSpec::parse(s)).collect();
                workspace::create(cfg, name, &parsed, branch, base, None, cold, Some(&me))
            }
            Some(h) => {
                let mut args: Vec<String> = vec!["wt".into(), "workspace".into(), "create".into(), format!("--coordinator={me}")];
                args.extend(specs.iter().map(|s| format!("--repo={s}")));
                if let Some(b) = branch {
                    args.push(format!("--branch={b}"));
                }
                if let Some(b) = base {
                    args.push(format!("--base={b}"));
                }
                if cold {
                    args.push("--cold".into());
                }
                args.extend(["--".into(), name.to_string()]);
                on_host(h, &args, None)
            }
        };
        match result {
            Ok(v) => done.push((host.clone(), v)),
            Err((code, msg)) => {
                for (h, v) in &done {
                    roll_back(cfg, h.as_deref(), &leased_now(v));
                }
                let hint = if code == "missing_repo" {
                    " (clone it there first: clone_repo, or `workspan wt clone <url>` on that machine)"
                } else {
                    ""
                };
                return Err((code, format!("{msg}{hint}")));
            }
        }
    }

    // One full manifest: this machine's record, then each host's own entries as it reported them.
    let mut ws = workspace::load(name).unwrap_or_else(|| Workspace {
        name: name.to_string(),
        ..Default::default()
    });
    ws.coordinator = Some(me);
    ws.base = base.map(str::to_string).or(ws.base);
    ws.task = task.map(str::to_string).or(ws.task);
    for (host, v) in &done {
        let Some(h) = host else { continue };
        let theirs: Vec<Entry> = serde_json::from_value(v["entries"].clone()).unwrap_or_default();
        ws.entries.retain(|e| !e.host.as_deref().is_some_and(|eh| eh.eq_ignore_ascii_case(h)));
        ws.entries.extend(theirs.into_iter().filter(|e| e.host.as_deref().is_some_and(|eh| eh.eq_ignore_ascii_case(h))));
    }
    let text = serde_json::to_string(&ws).map_err(|e| ("invalid", e.to_string()))?;
    let mut out = workspace::adopt(ws.clone())?;
    let mut synced = serde_json::Map::new();
    for (host, _) in &done {
        let Some(h) = host else { continue };
        let ok = on_host(h, &["wt".into(), "workspace".into(), "adopt".into()], Some(&text));
        synced.insert(h.clone(), json!(ok.is_ok()));
    }
    if let (Some(task), Some(primary)) = (ws.task.as_deref(), ws.entries.first()) {
        out["task_claimed"] = json!(bn_core::task_store::claim(cfg, task, &primary.repo, &primary.branch).unwrap_or(false));
    }
    out["synced"] = Value::Object(synced);
    Ok(out)
}

/// This machine's status, with each remote entry's live details from its own machine. A host
/// that cannot be reached keeps the GitHub view of its entries and is marked unreachable.
fn status(name: &str) -> Result<Value, Failure> {
    let mut out = workspace::status(name)?;
    let hosts: Vec<String> = out["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["host"].as_str().map(str::to_string))
        .filter(|h| !is_here(h))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    for h in hosts {
        let remote = on_host(&h, &["wt".into(), "workspace".into(), "status".into(), "--".into(), name.to_string()], None);
        for entry in out["entries"].as_array_mut().into_iter().flatten() {
            if entry["host"].as_str() != Some(h.as_str()) {
                continue;
            }
            match &remote {
                Ok(r) => {
                    let live = r["entries"].as_array().into_iter().flatten().find(|x| {
                        x["host"].as_str() == Some(h.as_str()) && x["repo"] == entry["repo"]
                    });
                    if let Some(live) = live {
                        *entry = live.clone();
                    }
                    entry["reachable"] = json!(true);
                }
                Err((_, msg)) => {
                    entry["reachable"] = json!(false);
                    entry["error"] = json!(msg);
                }
            }
        }
    }
    Ok(out)
}

/// Finish on every machine holding part of the workspace: the remote hosts first, then here.
fn finish(cfg: &Config, name: &str, force: bool) -> Result<Value, Failure> {
    let ws = workspace::load(name).ok_or_else(|| ("not_found", format!("no workspace named '{name}'")))?;
    let hosts: std::collections::BTreeSet<String> =
        ws.entries.iter().filter(|e| !e.is_local()).filter_map(|e| e.host.clone()).collect();
    let mut per_host = serde_json::Map::new();
    let mut all_done = true;
    for h in hosts {
        let mut args: Vec<String> = vec!["wt".into(), "workspace".into(), "finish".into()];
        if force {
            args.push("--force".into());
        }
        args.extend(["--".into(), name.to_string()]);
        let r = on_host(&h, &args, None).unwrap_or_else(|(_, msg)| json!({ "done": false, "error": msg }));
        all_done &= r["done"] == true;
        per_host.insert(h, r);
    }
    let here = if ws.entries.iter().any(Entry::is_local) {
        workspace::finish(cfg, name, force)?
    } else {
        json!({ "done": true, "released": [] })
    };
    all_done &= here["done"] == true;
    per_host.insert(machine_name(), here);
    Ok(json!({ "name": name, "done": all_done, "hosts": per_host }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_follows_the_last_at() {
        assert_eq!(split_host("api"), ("api".into(), None));
        assert_eq!(split_host("api:feat/x@edd"), ("api:feat/x".into(), Some("edd".into())));
        assert_eq!(split_host("api@"), ("api@".into(), None));
    }

    #[test]
    fn a_host_that_could_be_an_ssh_option_never_reaches_ssh() {
        let err = on_host("-oProxyCommand=x", &["wt".into()], None).unwrap_err();
        assert_eq!(err.0, "invalid");
    }

    #[test]
    fn a_command_from_another_machine_never_fans_out_again() {
        let status = WorkspaceCmd::Status { name: "w".into() };
        let create = WorkspaceCmd::Create {
            name: "w".into(),
            repos: vec!["a@edd".into()],
            branch: None,
            base: None,
            task: None,
            cold: false,
            coordinator: None,
        };
        assert!(handles(&create));
        let _g = bn_core::test_support::env_lock();
        let _here = bn_core::test_support::EnvGuard::set(HERE_ONLY, "1");
        assert!(!handles(&create) && !handles(&status));
    }
}
