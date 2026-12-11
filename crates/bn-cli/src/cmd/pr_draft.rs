//! `workspan pr draft [title]`: give the current branch a draft PR from minute one, and record it.
//! Port of draft-pr.sh.
//!
//! A fresh worktree has nothing to push, and GitHub refuses a PR with no commits beyond its base,
//! so this makes an empty `chore: start <branch>` commit, pushes with upstream tracking (which arms
//! autopush), opens a draft PR, and records it with `workspan pr <url>`. Idempotent: a branch that
//! already has a PR only gets it recorded. Any non-GitHub remote is a clean skip (exit 0).

use crate::wt::noreply;
use std::path::Path;
use std::process::{Command, Stdio};

fn say(msg: &str) {
    println!("draft-pr: {msg}");
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Run git with its output passed through; Err carries a message for the caller to print.
fn git_run(dir: &Path, args: &[&str]) -> Result<(), String> {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok.then_some(()).ok_or_else(|| format!("git {} failed", args.join(" ")))
}

fn default_branch(dir: &Path) -> String {
    git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .map(|d| d.trim_start_matches("origin/").to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "main".to_string())
}

fn on_github(dir: &Path) -> bool {
    git(dir, &["remote", "get-url", "origin"]).is_some_and(|u| u.contains("github.com"))
}

/// Record the PR on the branch's local links; a failure is a warning, the PR exists either way.
fn record(url: &str) {
    let ok = std::env::current_exe().is_ok_and(|exe| {
        Command::new(exe)
            .args(["pr", url])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    });
    if !ok {
        say(&format!("warning: could not record {url} with workspan pr"));
    }
    say(url);
}

fn gh(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("gh")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

pub(crate) fn run(title: Option<String>) -> i32 {
    let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
    match draft(&dir, title) {
        Ok(_) => 0,
        Err(msg) => {
            eprintln!("draft-pr: {msg}");
            1
        }
    }
}

/// Open (or find) the branch's draft PR: Ok(Some(url)), or Ok(None) for a non-GitHub origin.
pub(crate) fn draft(dir: &Path, title: Option<String>) -> Result<Option<String>, String> {
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok_or("detached HEAD — nothing to open a PR for")?;
    let base = default_branch(dir);
    if branch == base {
        return Err(format!("on {base} — draft PRs are for feature branches"));
    }
    if !on_github(dir) {
        say("origin is not GitHub — skipped (ADO not supported yet)");
        return Ok(None);
    }
    // commit-privacy, before anything can be pushed: the identity a new commit would get, and
    // every commit not yet on a remote.
    for who in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
        if !git(dir, &["var", who]).is_some_and(|id| id.contains("@users.noreply.github.com>")) {
            return Err(format!("{who} is not a GitHub noreply address — set it before publishing"));
        }
    }
    noreply::gate(dir).map_err(|bad| format!("{}\nrefusing to push", noreply::gate_message(&bad)))?;

    let tracked = git(dir, &["rev-parse", "--abbrev-ref", "@{u}"]).is_some();
    if let Some(url) = existing_pr(dir, &branch) {
        if !tracked {
            git_run(dir, &["push", "-q", "-u", "origin", &branch])?;
        }
        record(&url);
        return Ok(Some(url));
    }
    git_run(dir, &["fetch", "-q", "origin", &base])?;
    let ahead = git(dir, &["rev-list", "--count", &format!("origin/{base}..HEAD")]);
    if ahead.as_deref() == Some("0") {
        git_run(dir, &["commit", "-q", "--allow-empty", "-m", &format!("chore: start {branch}")])?;
    }
    git_run(dir, &["push", "-q", "-u", "origin", &branch])?;
    let title = title.unwrap_or_else(|| branch.clone());
    let body = "Tentative draft opened when the worktree was created; commits land here as they are made.\n\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n";
    let url = gh(
        dir,
        &["pr", "create", "--draft", "--base", &base, "--head", &branch, "--title", &title, "--body", body],
    )
    .ok_or("gh pr create failed")?;
    record(&url);
    Ok(Some(url))
}

fn existing_pr(dir: &Path, branch: &str) -> Option<String> {
    let out = Command::new("gh")
        .args(["pr", "view", branch, "--json", "url", "-q", ".url"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !url.is_empty()).then_some(url)
}

/// The SessionStart nudge (port of draft-pr-nudge.sh): on a named, non-default branch of a GitHub
/// repo with no upstream, tell the agent to open its draft PR. Local checks only, so it is instant.
pub(crate) fn nudge_line(dir: &Path) -> Option<String> {
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let default = default_branch(dir);
    if [default.as_str(), "main", "master"].contains(&branch.as_str()) || !on_github(dir) {
        return None;
    }
    if git(dir, &["rev-parse", "--abbrev-ref", "@{u}"]).is_some() {
        return None;
    }
    Some(format!(
        "[workspan] Branch '{branch}' has no remote yet. Before other work, spawn a background Haiku subagent to open its draft PR (AGENTS.md: Branches live on the remote)."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn the_nudge_fires_only_on_an_unpublished_feature_branch_of_a_github_repo() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        sh(d, &["init", "-q", "-b", "main"]);
        sh(d, &["remote", "add", "origin", "https://github.com/o/r.git"]);
        assert_eq!(nudge_line(d), None, "the default branch is silent");
        sh(d, &["checkout", "-q", "-b", "feat"]);
        assert!(nudge_line(d).is_some_and(|l| l.contains("'feat' has no remote yet")));
        sh(d, &["remote", "set-url", "origin", "https://dev.azure.com/o/p/_git/r"]);
        assert_eq!(nudge_line(d), None, "non-GitHub remotes are silent");
    }

    #[test]
    fn a_non_github_origin_is_a_clean_skip() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        sh(d, &["init", "-q", "-b", "main"]);
        sh(d, &["remote", "add", "origin", "https://dev.azure.com/o/p/_git/r"]);
        sh(d, &["checkout", "-q", "-b", "feat"]);
        assert_eq!(draft(d, None), Ok(None));
    }
}
