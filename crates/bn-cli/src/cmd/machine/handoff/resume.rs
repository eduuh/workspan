use super::{
    inspect, query, remote_entries, safe_ssh_host, ssh_args, Config, Member, Result, Target,
};
use crate::cli::machine_cmd::ResumeArgs;
use crate::cmd::tmux_reconcile::{decide, Decision};
use bn_core::agent::{parse_window_rows, TmuxWindowRow, WINDOW_FORMAT};
use bn_core::tmux::{exact_target, tmux_raw, tmux_try, TmuxError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

const TAG: &str = "machine-resume";

#[derive(Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
struct Intent {
    host: String,
    session: String,
    read_only: bool,
}

pub(crate) fn valid_session(target: &str) -> bool {
    let valid = |part: &str| safe_ssh_host(part) && !part.starts_with('@');
    target
        .split_once(':')
        .map_or_else(|| valid(target), |(s, w)| valid(s) && valid(w))
}

fn path() -> PathBuf {
    bn_core::resolver::config_dir().join("managed-views.json")
}

fn saved() -> Result<BTreeSet<Intent>> {
    match std::fs::read(path()) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e),
    }
}

pub(crate) fn remember(host: &str, session: &str, read_only: bool) -> Result<()> {
    let _lock = bn_core::fs::FileLock::acquire_required(&path())?;
    let mut views = saved()?;
    if views.insert(Intent {
        host: host.into(),
        session: session.into(),
        read_only,
    }) {
        let mut file = tempfile::NamedTempFile::new_in(bn_core::resolver::config_dir())?;
        serde_json::to_writer(&mut file, &views)?;
        file.as_file().sync_all()?;
        file.persist(path())?;
    }
    Ok(())
}

pub(crate) fn find_live(key: &str) -> Result<Option<String>> {
    let listing = match tmux_try(&[
        "list-panes",
        "-a",
        "-F",
        "#{pane_id}\t#{pane_dead}\t#{pane_pid}\t#{@workspan_ssh}",
    ]) {
        Ok(listing) => listing,
        Err(TmuxError::NoServer) => return Ok(None),
        Err(e) => return Err(io::Error::other(e.to_string())),
    };
    Ok(listing.lines().find_map(|line| {
        let mut fields = line.split('\t');
        let (pane, dead, pid, owner) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        // A respawned pane can retain its options but no longer hosts our supervisor.
        (dead == "0" && owner == format!("{pid}:{key}")).then(|| pane.to_owned())
    }))
}

pub(super) fn windows() -> Vec<TmuxWindowRow> {
    parse_window_rows(&tmux_raw(&["list-windows", "-a", "-F", WINDOW_FORMAT]).unwrap_or_default())
}

pub(super) fn window(target: &Target, windows: &[TmuxWindowRow]) -> Option<String> {
    let root = target.worktree.canonicalize().ok()?;
    let branch = bn_wt::wt::sanitize_branch(&target.branch);
    let mut matches = windows.iter().filter(|row| {
        let Some((session, name)) = row.target.split_once(':') else {
            return false;
        };
        if !valid_session(&row.target)
            || (!row.repo.is_empty() && !row.repo.eq_ignore_ascii_case(&target.repo))
            || (!row.branch.is_empty() && bn_wt::wt::sanitize_branch(&row.branch) != branch)
        {
            return false;
        }
        if !row.worktree.is_empty() {
            return Path::new(&row.worktree)
                .canonicalize()
                .is_ok_and(|wt| wt == root);
        }
        // Resurrect loses user options. Use the same two signals as tmux-reconcile.
        session.eq_ignore_ascii_case(&target.repo)
            && Path::new(&row.pane_path)
                .canonicalize()
                .is_ok_and(|p| p.starts_with(&root))
            && matches!(
                decide(
                    name,
                    "",
                    Some((target.repo.clone(), branch.clone(), row.pane_path.clone()))
                ),
                Decision::Stamp(_)
            )
    });
    let row = matches.next()?;
    matches.next().is_none().then(|| row.target.clone())
}

#[derive(Serialize)]
struct Choice {
    host: String,
    session: Option<String>,
    repo: Option<String>,
    read_only: bool,
    status: String,
}

impl Choice {
    fn check(&mut self, cfg: &Config, probe: bool) -> Result<()> {
        let Some(session) = self.session.as_deref() else {
            return Ok(());
        };
        if !valid_session(session) {
            return Err(io::Error::other("invalid session"));
        }
        let mode = if self.read_only { "ro" } else { "rw" };
        let target = if session.contains(':') {
            exact_target(session)
        } else {
            format!("={session}:")
        };
        let args = ssh_args(
            cfg,
            &self.host,
            &["tmux", "list-panes", "-t", &target, "-F", "#{pane_dead}"],
        )?;
        if find_live(&format!("{}:{session}:{mode}", self.host))?.is_some() {
            self.status = "open".into();
        } else if probe && !query(&args, None)?.lines().any(|l| l == "0") {
            self.status = "missing".into();
        } else {
            self.status = "ready".into();
        }
        Ok(())
    }
}

fn workspace_views(cfg: &Config, name: &str, host: Option<&str>) -> Result<Vec<Choice>> {
    let mut groups = BTreeMap::<String, Vec<Target>>::new();
    if let Some(host) = host {
        groups.entry(host.into()).or_default();
    } else {
        for e in remote_entries(name)? {
            if let Some(h) = &e.host {
                groups
                    .entry(h.clone())
                    .or_default()
                    .push(Target::new(name, &e));
            }
        }
    }
    let mut choices = vec![];
    for (host, expected) in groups {
        let remote = inspect(cfg, &host, name);
        let status = remote
            .as_ref()
            .err()
            .map_or_else(|| "missing".into(), ToString::to_string);
        let members = remote.unwrap_or_default();
        let entries = if expected.is_empty() {
            members
        } else {
            expected
                .into_iter()
                .map(|target| {
                    let window = members
                        .iter()
                        .find(|m| m.target == target)
                        .and_then(|m| m.window.clone());
                    Member { target, window }
                })
                .collect()
        };
        if entries.is_empty() {
            choices.push(Choice {
                host,
                repo: None,
                session: None,
                read_only: false,
                status,
            });
            continue;
        }
        choices.extend(entries.into_iter().map(|m| Choice {
            host: host.clone(),
            repo: Some(m.target.repo),
            session: m.window,
            read_only: false,
            status: status.clone(),
        }));
    }
    Ok(choices)
}

fn choices(cfg: &Config, args: &ResumeArgs) -> Result<Vec<Choice>> {
    let mut rows = match args.workspace.as_deref() {
        Some(name) => workspace_views(cfg, name, args.host.as_deref())?,
        None => saved()?
            .into_iter()
            .filter(|i| args.host.as_ref().is_none_or(|host| host == &i.host))
            .map(|i| Choice {
                host: i.host,
                session: Some(i.session),
                repo: None,
                read_only: i.read_only,
                status: String::new(),
            })
            .collect(),
    };
    for row in &mut rows {
        row.read_only |= args.read_only;
        if let Err(e) = row.check(cfg, args.workspace.is_none()) {
            row.status = e.to_string();
        }
    }
    Ok(rows)
}

pub(crate) fn resume(cfg: &Config, args: ResumeArgs, json: bool) {
    let fail = |e: io::Error| -> ! { crate::fail_json(json, TAG, "resume_failed", &e.to_string()) };
    let rows = choices(cfg, &args).unwrap_or_else(|e| fail(e));
    if !json {
        for (i, row) in rows.iter().enumerate() {
            let mode = if row.read_only { "ro" } else { "rw" };
            let target = row
                .session
                .as_ref()
                .or(row.repo.as_ref())
                .map_or("—", String::as_str);
            println!("{}) {}  {target}  {mode}  {}", i + 1, row.host, row.status);
        }
        if rows.is_empty() {
            println!("No saved managed views. Use --workspace NAME [--host HOST].");
        }
    }
    if args.dry_run || rows.is_empty() || (json && args.select.is_none()) {
        if json {
            crate::json_ok(TAG, serde_json::json!({ "views": rows }));
        }
        return;
    }
    let selected = match args.select {
        Some(n) => n,
        None if !io::stdin().is_terminal() => {
            crate::fail("Use --dry-run or --select N to choose a view")
        }
        None => {
            eprint!("Resume view number (Enter to cancel): ");
            io::stderr().flush().unwrap_or_else(|e| fail(e));
            let mut answer = String::new();
            io::stdin()
                .read_line(&mut answer)
                .unwrap_or_else(|e| fail(e));
            if answer.trim().is_empty() {
                return;
            }
            answer
                .trim()
                .parse()
                .unwrap_or_else(|_| crate::fail("Invalid selection"))
        }
    };
    let row = selected
        .checked_sub(1)
        .and_then(|i| rows.get(i))
        .unwrap_or_else(|| crate::fail_json(json, TAG, "invalid_selection", "Invalid selection"));
    let session = row
        .session
        .as_deref()
        .filter(|_| matches!(row.status.as_str(), "ready" | "open"))
        .unwrap_or_else(|| crate::fail_json(json, TAG, "unavailable", &row.status));
    crate::connect::managed(cfg, &row.host, Some(session), row.read_only, false);
    if json {
        crate::json_ok(TAG, serde_json::json!({ "selected": row }));
    }
}
