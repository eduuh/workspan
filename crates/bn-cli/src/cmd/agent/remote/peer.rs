use super::{launch, Reply, Request, Response, Target, REQUEST_LIMIT};
use crate::edit::remote as editor;
use bn_core::flock::{self, FlockOutcome, LockGuard};
use std::io::{self, Error, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) fn serve() {
    let response: Response = receive(io::stdin().lock()).map_err(|e| e.to_string());
    if let Err(e) = serde_json::to_writer(io::stdout().lock(), &response) {
        crate::fail(&format!("workspan agent remote-v1: {e}"));
    }
}

fn receive(input: impl Read) -> io::Result<Reply> {
    let mut bytes = Vec::new();
    input
        .take(REQUEST_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > REQUEST_LIMIT {
        return Err(Error::other("oversized remote-v1 request"));
    }
    match serde_json::from_slice(&bytes)? {
        Request::Launch { target, launch } => {
            let _guard = target.lock()?;
            launch::start(&target, &launch).map(Reply::Agent)
        }
        Request::Editor { target } => {
            let _guard = target.lock()?;
            let wt = checkout(&target.root, &target.repo, &target.branch)?;
            editor::setup(&wt, &target.repo, &target.window()).map(Reply::Editor)
        }
        Request::EditorAlive { socket } => Ok(Reply::Alive(editor::alive(&socket))),
    }
}

impl Target {
    fn lock(&self) -> io::Result<LockGuard> {
        validate(&self.root, &self.repo, &self.branch)?;
        // Two explicit starts can race even if neither client retries.
        let key = bn_core::hash::fnv1a64(format!("{}:{}", self.repo, self.window()).as_bytes());
        let path = bn_core::editor::ensure_runtime_dir().join(format!("remote-{key:016x}.lock"));
        let file = flock::open_lock_file(&path).map_err(Error::other)?;
        match flock::lock(&file) {
            FlockOutcome::Acquired => Ok(LockGuard::new(file)),
            FlockOutcome::Held => Err(Error::other("remote setup in progress")),
            FlockOutcome::Failed(e) => Err(Error::other(e)),
        }
    }
}

fn validate(root: &Path, repo: &str, branch: &str) -> io::Result<()> {
    let invalid = |s: &str| {
        matches!(s, "" | "." | "..") || s.contains([':', ';']) || s.chars().any(char::is_control)
    };
    if !root.is_absolute()
        || invalid(repo)
        || repo.contains('/')
        || repo.starts_with('-')
        || branch.starts_with('-')
        || branch.split('/').any(invalid)
    {
        return Err(Error::other("invalid remote checkout target"));
    }
    Ok(())
}

fn existing_checkout(root: &Path, repo: &str, branch: &str) -> Option<PathBuf> {
    let base = root.join(repo);
    let main = base.join("main");
    if let Some(rows) =
        crate::git::git_capture(&["worktree", "list", "--porcelain"], Some(&main), false)
    {
        if let Some(wt) = crate::wt::parse_worktree_porcelain(&rows)
            .into_iter()
            .find(|row| row.branch.as_deref() == Some(branch) && row.path.is_dir())
        {
            return Some(wt.path);
        }
    }
    let conventional = base.join(branch);
    let actual = crate::git::git_capture(
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        Some(&conventional),
        false,
    )?;
    (actual == branch
        && bn_core::resolver::repo_root(&conventional)?
            .canonicalize()
            .ok()?
            == conventional.canonicalize().ok()?)
    .then_some(conventional)
}

pub(super) fn checkout(root: &Path, repo: &str, branch: &str) -> io::Result<PathBuf> {
    if let Some(wt) = existing_checkout(root, repo, branch) {
        return Ok(wt);
    }
    let main = root.join(repo).join("main");
    if main.is_dir() {
        Command::new(std::env::current_exe()?)
            .args(["wt", "add", "--no-tmux", "--", branch])
            .current_dir(&main)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
    }
    existing_checkout(root, repo, branch).ok_or_else(|| Error::other(format!(
        "{branch} has no checkout there, and none could be made; push it first: git push -u origin {branch}"
    )))
}
