//! Workspaces: one piece of work spanning several repos. A workspace is a local manifest naming,
//! per repo, the branch and the worktree [`get_json::get_worktree`] leased for it. It adds no lease
//! or reclaim machinery of its own: leasing is `get_worktree`, giving back is
//! [`crate::wt::reclaim_one`] (the body of `cleanup_one`), PR state is [`wt::pr_state`].
//!
//! What it adds is the rule that a workspace is done only when **every** repo's PR is finished:
//! `cleanup_one` asks [`gate`] first, so the merge hook, `wt reap` and `wt cleanup --all` hold a
//! member whose PR merged early, and release the whole workspace once the last one lands.
//!
//! The manifest lives in the machine's state dir, not the synced task doc: worktree paths belong
//! to the machine that leased them.
use super::get_json::get_worktree;
use super::*;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub repo: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub pooled: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Workspace {
    pub name: String,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    pub entries: Vec<Entry>,
}

/// One `--repo` argument: `repo` or `repo:branch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoSpec {
    pub repo: String,
    pub branch: Option<String>,
}

impl RepoSpec {
    pub fn parse(s: &str) -> RepoSpec {
        match s.split_once(':') {
            Some((repo, branch)) if !branch.is_empty() => RepoSpec {
                repo: repo.to_string(),
                branch: Some(branch.to_string()),
            },
            _ => RepoSpec {
                repo: s.trim_end_matches(':').to_string(),
                branch: None,
            },
        }
    }
}

type Failure = (&'static str, String);

/// A name that is one path component: what the orchestrator's `plain_name` accepts, minus `/`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("..")
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace() || c.is_control())
}

fn dir() -> PathBuf {
    bn_core::resolver::state_dir().join("workspaces")
}

fn manifest_path(name: &str) -> PathBuf {
    dir().join(format!("{name}.json"))
}

pub fn load(name: &str) -> Option<Workspace> {
    if !valid_name(name) {
        return None;
    }
    let text = std::fs::read_to_string(manifest_path(name)).ok()?;
    serde_json::from_str(&text).ok()
}

fn save(ws: &Workspace) -> std::io::Result<()> {
    let path = manifest_path(&ws.name);
    std::fs::create_dir_all(dir())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(ws)?)?;
    std::fs::rename(tmp, path)
}

/// Write `ws`, or drop its manifest once nothing is left in it.
fn store(ws: &Workspace) {
    if ws.entries.is_empty() {
        let _ = std::fs::remove_file(manifest_path(&ws.name));
    } else {
        let _ = save(ws);
    }
}

/// Every workspace on this machine, by name.
pub fn all() -> Vec<Workspace> {
    let mut out: Vec<Workspace> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e
                .file_name()
                .to_string_lossy()
                .strip_suffix(".json")?
                .to_string();
            load(&name)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The workspace and entry whose worktree contains `wt_path`.
fn member_of(wt_path: &Path) -> Option<(Workspace, Entry)> {
    let path = canon(wt_path);
    all().into_iter().find_map(|ws| {
        let entry = ws
            .entries
            .iter()
            .find(|e| path.starts_with(canon(&e.worktree)))?
            .clone();
        Some((ws, entry))
    })
}

/// A PR that will not change any more: merged, or closed unmerged (abandoned).
fn finished(state: &str) -> bool {
    matches!(state, "MERGED" | "CLOSED")
}

/// The live PR state for an entry's branch, the same lookup `reap_reason` makes.
fn entry_pr_state(e: &Entry) -> String {
    match wt::find_bare_repo(&e.worktree) {
        Some(bare) => wt::pr_state(&wt::remote_for(&bare), &e.branch),
        None => "NONE".to_string(),
    }
}

fn pending_with(ws: &Workspace, pr: &impl Fn(&Entry) -> String) -> Vec<String> {
    ws.entries
        .iter()
        .filter(|e| !finished(&pr(e)))
        .map(|e| e.repo.clone())
        .collect()
}

/// May the worktree at `wt_path` be reclaimed on its own?
#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    /// Not part of any workspace: reclaim as usual.
    NotMember,
    /// Part of `name`, whose `pending` repos still have unfinished PRs: hold it.
    Waiting { name: String, pending: Vec<String> },
    /// Part of `name`, and every PR is finished: release the whole workspace.
    Complete { name: String },
}

pub fn gate(wt_path: &Path) -> Gate {
    gate_with(wt_path, &entry_pr_state)
}

fn gate_with(wt_path: &Path, pr: &impl Fn(&Entry) -> String) -> Gate {
    let Some((ws, _)) = member_of(wt_path) else {
        return Gate::NotMember;
    };
    let pending = pending_with(&ws, pr);
    if pending.is_empty() {
        Gate::Complete { name: ws.name }
    } else {
        Gate::Waiting {
            name: ws.name,
            pending,
        }
    }
}

/// Drop the entry holding `wt_path` from its workspace: a forced cleanup took it out of the group.
pub fn forget(wt_path: &Path) {
    if let Some((mut ws, entry)) = member_of(wt_path) {
        ws.entries.retain(|e| *e != entry);
        store(&ws);
    }
}

fn to_json(ws: &Workspace) -> Value {
    json!({
        "name": ws.name,
        "task": ws.task,
        "base": ws.base,
        "entries": ws.entries,
    })
}

/// Lease a worktree in every repo of `specs` for workspace `name`, all or nothing. Re-running is
/// idempotent (same paths back) and adds any repo not yet in the workspace.
pub fn create(
    cfg: &Config,
    name: &str,
    specs: &[RepoSpec],
    branch: Option<&str>,
    base: Option<&str>,
    task: Option<&str>,
    cold: bool,
) -> Result<Value, Failure> {
    if !valid_name(name) {
        return Err((
            "invalid",
            format!("workspace name '{name}' is not a plain name"),
        ));
    }
    if specs.is_empty() {
        return Err((
            "invalid",
            "a workspace needs at least one --repo".to_string(),
        ));
    }
    let mut ws = load(name).unwrap_or_else(|| Workspace {
        name: name.to_string(),
        ..Default::default()
    });
    ws.base = base.map(str::to_string).or(ws.base);
    ws.task = task.map(str::to_string).or(ws.task);
    let holder = format!("workspace:{name}");
    let mut leased_now: Vec<PathBuf> = Vec::new();
    for spec in specs {
        let known = ws
            .entries
            .iter()
            .find(|e| e.repo.eq_ignore_ascii_case(&spec.repo));
        let br = spec
            .branch
            .clone()
            .or_else(|| known.map(|e| e.branch.clone()))
            .unwrap_or_else(|| branch.unwrap_or(name).to_string());
        let got = match get_worktree(
            cfg,
            &spec.repo,
            &br,
            ws.base.as_deref(),
            Some(holder.clone()),
            cold,
        ) {
            Ok(v) => v,
            Err((code, msg)) => {
                rollback(cfg, &leased_now);
                return Err((code, format!("{}: {msg}", spec.repo)));
            }
        };
        let entry = Entry {
            repo: got["repo"].as_str().unwrap_or(&spec.repo).to_string(),
            branch: br,
            worktree: PathBuf::from(got["worktree"].as_str().unwrap_or_default()),
            pooled: got["pooled"].as_bool().unwrap_or(false),
        };
        if entry.pooled && got["created"].as_bool() == Some(true) {
            leased_now.push(entry.worktree.clone());
        }
        ws.entries
            .retain(|e| !e.repo.eq_ignore_ascii_case(&entry.repo));
        ws.entries.push(entry);
    }
    if let Err(e) = save(&ws) {
        rollback(cfg, &leased_now);
        return Err((
            "write_failed",
            format!("could not save workspace {name}: {e}"),
        ));
    }
    let mut out = to_json(&ws);
    if let (Some(task), Some(primary)) = (ws.task.as_deref(), ws.entries.first()) {
        let claimed =
            bn_core::task_store::claim(cfg, task, &primary.repo, &primary.branch).unwrap_or(false);
        out["task_claimed"] = json!(claimed);
    }
    Ok(out)
}

/// Hand back the slots one failed `create` leased, so a half-made workspace holds nothing.
fn rollback(cfg: &Config, slots: &[PathBuf]) {
    for slot in slots {
        let _ = release_slot(cfg, slot, false);
    }
}

/// The manifest plus each entry's PR, dirty and ahead counts, and whether the workspace is done.
pub fn status(name: &str) -> Result<Value, Failure> {
    let ws = load(name).ok_or_else(|| ("not_found", format!("no workspace named '{name}'")))?;
    let mut pending = Vec::new();
    let entries: Vec<Value> = ws
        .entries
        .iter()
        .map(|e| {
            let pr = entry_pr_state(e);
            if !finished(&pr) {
                pending.push(e.repo.clone());
            }
            let exists = e.worktree.is_dir();
            json!({
                "repo": e.repo,
                "branch": e.branch,
                "worktree": e.worktree,
                "pooled": e.pooled,
                "exists": exists,
                "pr": pr,
                "dirty": if exists { wt::dirty_count(&e.worktree.to_string_lossy()) } else { 0 },
                "ahead": if exists { wt::commits_ahead(&e.worktree) } else { 0 },
            })
        })
        .collect();
    Ok(json!({
        "name": ws.name,
        "task": ws.task,
        "base": ws.base,
        "entries": entries,
        "done": pending.is_empty(),
        "pending": pending,
    }))
}

pub fn list() -> Value {
    json!({ "workspaces": all().iter().map(to_json).collect::<Vec<_>>() })
}

/// Release workspace `name` if every PR is finished; with `force`, release it regardless.
pub fn finish(cfg: &Config, name: &str, force: bool) -> Result<Value, Failure> {
    let ws = load(name).ok_or_else(|| ("not_found", format!("no workspace named '{name}'")))?;
    if !force {
        let pending = pending_with(&ws, &entry_pr_state);
        if !pending.is_empty() {
            return Ok(json!({ "name": name, "done": false, "pending": pending }));
        }
    }
    Ok(release_all(cfg, ws, force))
}

/// Reclaim every entry through the one reclaim path. Entries that refuse (a dirty tree) stay in
/// the manifest; once it is empty the manifest goes, the task is closed and one notice is raised.
pub(crate) fn release_all(cfg: &Config, mut ws: Workspace, force: bool) -> Value {
    let (_, worktree_dir) = wt::layout(cfg);
    let (mut released, mut kept) = (Vec::new(), Vec::new());
    ws.entries.retain(|e| {
        let gone = !e.worktree.is_dir()
            || crate::wt::reclaim_one(cfg, &e.worktree, &worktree_dir, force).is_ok();
        if gone {
            released.push(e.repo.clone());
        } else {
            kept.push(e.repo.clone());
        }
        !gone
    });
    store(&ws);
    let done = ws.entries.is_empty();
    if done {
        if let Some(task) = ws.task.as_deref() {
            close_task(cfg, task);
        }
        let _ = bn_core::attention::add(
            "wt-cleanup",
            &format!(
                "Workspace {} done: {} worktree(s) released",
                ws.name,
                released.len()
            ),
            "info",
            None,
            None,
            None,
            Some(&format!("workspace:{}:done", ws.name)),
            &bn_core::util::today(),
        );
    }
    json!({ "name": ws.name, "done": done, "released": released, "kept": kept })
}

/// Mark the workspace's task done, the same edit `workspan task do` makes. Best effort.
fn close_task(cfg: &Config, id: &str) {
    let store = bn_core::task_store::task_store(cfg);
    let _lock = store.lock();
    if let Ok(mut file) = store.load() {
        if file.mark_done(id, &bn_core::util::today()) {
            let _ = store.save(&file);
        }
    }
}

/// Run a `wt workspace` verb, answering with the data its `--json` envelope carries.
pub fn dispatch(cfg: &Config, action: wt::WorkspaceCmd) -> Result<Value, Failure> {
    match action {
        wt::WorkspaceCmd::Create {
            name,
            repos,
            branch,
            base,
            task,
            cold,
        } => {
            let specs: Vec<RepoSpec> = repos.iter().map(|r| RepoSpec::parse(r)).collect();
            create(
                cfg,
                &name,
                &specs,
                branch.as_deref(),
                base.as_deref(),
                task.as_deref(),
                cold,
            )
        }
        wt::WorkspaceCmd::Status { name } => status(&name),
        wt::WorkspaceCmd::List => Ok(list()),
        wt::WorkspaceCmd::Finish { name, force } => finish(cfg, &name, force),
    }
}

/// The human form: the same data, pretty-printed.
pub fn run(cfg: &Config, action: wt::WorkspaceCmd) -> bool {
    match dispatch(cfg, action) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            true
        }
        Err((_, msg)) => {
            eprintln!("{RED}{msg}{NC}");
            false
        }
    }
}

/// `wt pool return --json <path>`: hand one slot back and report the outcome. A workspace member
/// returned this way leaves its workspace.
pub fn return_json(cfg: &Config, target: Option<String>, force: bool) -> Result<Value, Failure> {
    let Some(slot) = target
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .and_then(|p| pool_slot_root(&p))
    else {
        return Err((
            "invalid",
            "wt pool return --json needs the absolute path of a pool slot".to_string(),
        ));
    };
    let outcome = release_slot(cfg, &slot, force);
    let ok = matches!(
        outcome,
        SlotRelease::Returned { .. } | SlotRelease::NotLeased { .. }
    );
    if !ok {
        let msg = outcome
            .message()
            .unwrap_or_else(|| format!("{} is not a pool slot", slot.display()));
        return Err(("not_returned", msg));
    }
    forget(&slot);
    Ok(serde_json::to_value(&outcome).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::super::git_integration_tests::build_repo_into;
    use super::*;
    use bn_core::test_support::{config, env_lock, EnvGuard};

    /// Two bare clones, `one` and `two`, each with `main` checked out at `worktree/<repo>/main`.
    fn layout(root: &Path) -> Config {
        for repo in ["one", "two"] {
            let bare = root.join("bare").join(format!("{repo}.git"));
            build_repo_into(&root.join("src").join(repo), &bare);
            let main = root.join("worktree").join(repo).join("main");
            assert!(wt::run_git(&[
                "--git-dir",
                &bare.to_string_lossy(),
                "worktree",
                "add",
                "--quiet",
                &main.to_string_lossy(),
                "main",
            ]));
        }
        TEST_OCCUPANTS.with(|c| *c.borrow_mut() = Some(BTreeMap::new()));
        config(root)
    }

    fn specs(repos: &[&str]) -> Vec<RepoSpec> {
        repos.iter().map(|r| RepoSpec::parse(r)).collect()
    }

    fn leased(pool_dir: &Path) -> usize {
        read_leases(pool_dir).slots.len()
    }

    #[test]
    fn repo_specs_take_an_optional_branch() {
        assert_eq!(RepoSpec::parse("api").branch, None);
        assert_eq!(
            RepoSpec::parse("api:feat/x").branch.as_deref(),
            Some("feat/x")
        );
        assert!(!valid_name("a/b") && !valid_name("-x") && !valid_name("..") && valid_name("demo"));
    }

    #[test]
    fn leases_every_repo_once_and_hands_the_same_paths_back() {
        let _g = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _wt = EnvGuard::set("WT_ROOT", tmp.path());
        let _st = EnvGuard::set("BN_STATE_DIR", tmp.path().join("state"));
        let cfg = layout(tmp.path());

        let first = create(
            &cfg,
            "demo",
            &specs(&["one", "two"]),
            None,
            None,
            None,
            false,
        )
        .expect("create");
        let entries = first["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries
            .iter()
            .all(|e| e["branch"] == "demo" && e["pooled"] == true));

        let again = create(
            &cfg,
            "demo",
            &specs(&["one", "two"]),
            None,
            None,
            None,
            false,
        )
        .expect("again");
        assert_eq!(again["entries"], first["entries"]);
        assert_eq!(all().len(), 1);
    }

    #[test]
    fn a_failing_repo_rolls_back_the_slots_already_leased() {
        let _g = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _wt = EnvGuard::set("WT_ROOT", tmp.path());
        let _st = EnvGuard::set("BN_STATE_DIR", tmp.path().join("state"));
        let cfg = layout(tmp.path());

        let err = create(
            &cfg,
            "demo",
            &specs(&["one", "nope"]),
            None,
            None,
            None,
            false,
        )
        .unwrap_err();
        assert_eq!(err.0, "missing_repo");
        assert!(err.1.starts_with("nope:"), "{}", err.1);
        assert_eq!(leased(&tmp.path().join("worktree/one/_pool")), 0);
        assert!(load("demo").is_none());
    }

    #[test]
    fn a_member_is_held_until_every_pr_is_finished() {
        let _g = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _wt = EnvGuard::set("WT_ROOT", tmp.path());
        let _st = EnvGuard::set("BN_STATE_DIR", tmp.path().join("state"));
        let cfg = layout(tmp.path());
        create(
            &cfg,
            "demo",
            &specs(&["one", "two"]),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let ws = load("demo").unwrap();
        let one = ws.entries[0].worktree.clone();

        let only_one_merged =
            |e: &Entry| if e.repo == "one" { "MERGED" } else { "OPEN" }.to_string();
        assert_eq!(
            gate_with(&one.join("src"), &only_one_merged),
            Gate::Waiting {
                name: "demo".into(),
                pending: vec!["two".into()]
            }
        );
        let all_done = |e: &Entry| if e.repo == "one" { "MERGED" } else { "CLOSED" }.to_string();
        assert_eq!(
            gate_with(&one, &all_done),
            Gate::Complete {
                name: "demo".into()
            }
        );
        assert_eq!(gate_with(tmp.path(), &all_done), Gate::NotMember);
    }

    #[test]
    fn releasing_returns_every_slot_and_drops_the_manifest() {
        let _g = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _wt = EnvGuard::set("WT_ROOT", tmp.path());
        let _st = EnvGuard::set("BN_STATE_DIR", tmp.path().join("state"));
        let cfg = layout(tmp.path());
        create(
            &cfg,
            "demo",
            &specs(&["one", "two"]),
            None,
            None,
            None,
            false,
        )
        .unwrap();

        let out = release_all(&cfg, load("demo").unwrap(), false);
        assert_eq!(out["done"], true, "{out}");
        assert_eq!(leased(&tmp.path().join("worktree/one/_pool")), 0);
        assert_eq!(leased(&tmp.path().join("worktree/two/_pool")), 0);
        assert!(load("demo").is_none());
    }

    #[test]
    fn a_dirty_member_is_kept_and_stays_in_the_manifest() {
        let _g = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _wt = EnvGuard::set("WT_ROOT", tmp.path());
        let _st = EnvGuard::set("BN_STATE_DIR", tmp.path().join("state"));
        let cfg = layout(tmp.path());
        create(
            &cfg,
            "demo",
            &specs(&["one", "two"]),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let ws = load("demo").unwrap();
        std::fs::write(ws.entries[1].worktree.join("wip.txt"), "unsaved").unwrap();

        let out = release_all(&cfg, ws, false);
        assert_eq!(out["done"], false);
        assert_eq!(out["kept"], json!(["two"]));
        assert_eq!(load("demo").unwrap().entries.len(), 1);
    }

    #[test]
    fn cleanup_one_holds_a_member_while_a_sibling_pr_is_open() {
        let _g = env_lock();
        let tmp = tempfile::tempdir().unwrap();
        let _wt = EnvGuard::set("WT_ROOT", tmp.path());
        let _st = EnvGuard::set("BN_STATE_DIR", tmp.path().join("state"));
        let cfg = layout(tmp.path());
        create(
            &cfg,
            "demo",
            &specs(&["one", "two"]),
            None,
            None,
            None,
            false,
        )
        .unwrap();
        let one = load("demo").unwrap().entries[0].worktree.clone();

        // No hosted remote, so no PR is finished: the member is held, not returned.
        assert!(crate::wt::cleanup_one(&cfg, &one, &tmp.path().join("worktree"), false).is_ok());
        assert_eq!(leased(&tmp.path().join("worktree/one/_pool")), 1);
        assert_eq!(load("demo").unwrap().entries.len(), 2);

        // Forced, it leaves the workspace and is returned alone.
        assert!(crate::wt::cleanup_one(&cfg, &one, &tmp.path().join("worktree"), true).is_ok());
        assert_eq!(leased(&tmp.path().join("worktree/one/_pool")), 0);
        assert_eq!(load("demo").unwrap().entries.len(), 1);
    }
}
