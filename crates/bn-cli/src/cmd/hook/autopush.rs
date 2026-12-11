//! `workspan hook autopush`: after a `git commit`, push it, so commits are always remote. Port of
//! autopush.sh. The push runs detached so the hook stays inside its timeout; its outcome (and every
//! skip that matters) goes to `${XDG_STATE_HOME:-~/.local/state}/workspan/autopush.log`.

use super::{command_dir, git, log_line};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

/// A segment that commits: `git … commit`, or the noreply wrappers around it.
fn commits(words: &[&str]) -> bool {
    let start = words.iter().position(|w| {
        *w == "git" || w.ends_with("/git") || w.ends_with("git-noreply") || *w == "noreply"
    });
    start.is_some_and(|i| words[i + 1..].contains(&"commit"))
}

/// Where and what to push: Some((remote, branch)) when this branch tracks a remote branch of its
/// own name, is not the default branch and is ahead of it.
fn push_target(dir: &Path) -> Option<(String, String)> {
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let default = git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .map(|d| d.trim_start_matches("origin/").to_string())
        .unwrap_or_else(|| "main".to_string());
    if [default.as_str(), "main", "master"].contains(&branch.as_str()) {
        return None;
    }
    let remote = git(dir, &["config", &format!("branch.{branch}.remote")])?;
    let merge = git(dir, &["config", &format!("branch.{branch}.merge")])?;
    // A branch tracking another branch (a feature cut from origin/main) must not push there.
    if merge != format!("refs/heads/{branch}") {
        return None;
    }
    let ahead = git(dir, &["rev-list", "--count", "@{u}..HEAD"])?;
    (ahead.parse::<u32>().ok()? > 0).then_some((remote, branch))
}

pub(super) fn run(payload: &Value) {
    if std::env::var("BN_AUTOPUSH_OFF").as_deref() == Ok("1") {
        return;
    }
    let Some(dir) = command_dir(payload, commits) else {
        return;
    };
    let Some((_, branch)) = push_target(&dir) else {
        return;
    };
    if let Err(bad) = crate::wt::noreply::gate(&dir) {
        let why = crate::wt::noreply::gate_message(&bad);
        log_line("autopush", &format!("SKIP {} {branch}: {why}", dir.display()));
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["hook", "autopush", "--push"])
        .arg(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let _ = cmd.spawn();
}

/// The detached half: push this worktree's branch to its own upstream and log the outcome.
pub(super) fn push(dir: &Path) {
    let Some((remote, branch)) = push_target(dir) else {
        return;
    };
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["push", "-q", &remote, &format!("HEAD:refs/heads/{branch}")])
        .stdin(Stdio::null())
        .output();
    let line = match out {
        Ok(o) if o.status.success() => format!("ok   {} {branch}", dir.display()),
        Ok(o) => format!(
            "FAIL {} {branch}: {}",
            dir.display(),
            String::from_utf8_lossy(&o.stderr).trim().replace('\n', " ")
        ),
        Err(e) => format!("FAIL {} {branch}: {e}", dir.display()),
    };
    log_line("autopush", &line);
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
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "1+u@users.noreply.github.com")
            .env("GIT_COMMITTER_EMAIL", "1+u@users.noreply.github.com")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A clone of a bare origin, on `main` with one commit pushed.
    fn clone() -> (tempfile::TempDir, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let bare = t.path().join("o.git");
        let work = t.path().join("w");
        sh(t.path(), &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
        sh(t.path(), &["clone", "-q", bare.to_str().unwrap(), work.to_str().unwrap()]);
        sh(&work, &["checkout", "-q", "-b", "main"]);
        sh(&work, &["commit", "-q", "--allow-empty", "-m", "base"]);
        sh(&work, &["push", "-q", "-u", "origin", "main"]);
        (t, work)
    }

    #[test]
    fn only_a_branch_ahead_of_its_own_upstream_is_pushed() {
        let (_t, w) = clone();
        sh(&w, &["commit", "-q", "--allow-empty", "-m", "on main"]);
        assert_eq!(push_target(&w), None, "the default branch is never auto-pushed");

        sh(&w, &["checkout", "-q", "-b", "feat", "--track", "origin/main"]);
        sh(&w, &["commit", "-q", "--allow-empty", "-m", "f1"]);
        assert_eq!(push_target(&w), None, "tracking origin/main must not push there");

        sh(&w, &["push", "-q", "-u", "origin", "feat"]);
        assert_eq!(push_target(&w), None, "nothing ahead");
        sh(&w, &["commit", "-q", "--allow-empty", "-m", "f2"]);
        assert_eq!(push_target(&w), Some(("origin".into(), "feat".into())));

        push(&w);
        assert_eq!(push_target(&w), None, "the detached half pushed it");
    }

    #[test]
    fn commit_segments_are_recognised() {
        assert!(commits(&["git", "commit", "-m", "_"]));
        assert!(commits(&["git", "-C", "/x", "commit"]));
        assert!(commits(&["/p/git-noreply", "commit", "-q"]));
        assert!(!commits(&["git", "status"]));
        assert!(!commits(&["echo", "commit"]));
    }
}
