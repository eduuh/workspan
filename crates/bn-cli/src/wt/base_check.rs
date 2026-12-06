//! `workspan wt base-check [--update]` — is this worktree's branch current with the default branch,
//! and, with `--update`, bring it current the one safe way. The mechanical half of the base
//! discipline every dispatched lane used to spell out in prose: an unpublished branch is rebased,
//! a published one gets the base merged in (history on the remote is never rewritten), and
//! anything that needs a human — a dirty tree, a detached HEAD, a conflict, a non-noreply
//! committer — stops with its own exit code. Conflicts are aborted, never resolved.

use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseState {
    Level,
    Updated,
    Behind,
    Dirty,
    Detached,
    Conflict,
    Identity,
    NoBase,
}

impl BaseState {
    fn name(self) -> &'static str {
        match self {
            Self::Level => "level",
            Self::Updated => "updated",
            Self::Behind => "behind",
            Self::Dirty => "dirty",
            Self::Detached => "detached",
            Self::Conflict => "conflict",
            Self::Identity => "identity",
            Self::NoBase => "no-base",
        }
    }

    pub(crate) fn exit_code(self) -> i32 {
        match self {
            Self::Level | Self::Updated => 0,
            Self::Behind => 10,
            Self::Dirty => 11,
            Self::Detached => 12,
            Self::Conflict => 13,
            Self::Identity => 14,
            Self::NoBase => 15,
        }
    }
}

#[derive(Debug)]
pub(crate) struct BaseCheck {
    pub state: BaseState,
    pub base: String,
    pub behind: u64,
    pub published: bool,
    pub conflicts: Vec<String>,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    git(dir, args).is_some()
}

/// The remote's default branch. Deliberately not the branch's upstream: once a feature branch is
/// pushed its upstream is itself, which would always read as level.
fn default_base(dir: &Path) -> Option<String> {
    git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .filter(|s| !s.is_empty())
        .into_iter()
        .chain(["origin/main".to_string(), "origin/master".to_string()])
        .find(|r| git_ok(dir, &["rev-parse", "--verify", "--quiet", r]))
}

/// commit-privacy for the commits an update creates: on a GitHub origin the committer must be a
/// noreply address. Other remotes pass.
fn identity_ok(dir: &Path) -> bool {
    let github = git(dir, &["remote", "get-url", "origin"]).is_some_and(|u| u.contains("github.com"));
    !github
        || git(dir, &["var", "GIT_COMMITTER_IDENT"])
            .is_some_and(|id| id.contains("@users.noreply.github.com>"))
}

pub(crate) fn check(dir: &Path, update: bool) -> BaseCheck {
    let _ = git(dir, &["fetch", "--quiet", "origin"]);
    let mut out = BaseCheck {
        state: BaseState::Level,
        base: String::new(),
        behind: 0,
        published: false,
        conflicts: Vec::new(),
    };
    let Some(branch) = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]) else {
        out.state = BaseState::Detached;
        return out;
    };
    let Some(base) = default_base(dir) else {
        out.state = BaseState::NoBase;
        return out;
    };
    out.base = base.clone();
    out.published = git_ok(
        dir,
        &["rev-parse", "--verify", "--quiet", &format!("refs/remotes/origin/{branch}")],
    );
    out.behind = git(dir, &["rev-list", "--count", &format!("HEAD..{base}")])
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    if out.behind == 0 {
        return out;
    }
    if git(dir, &["status", "--porcelain"]).is_some_and(|s| !s.is_empty()) {
        out.state = BaseState::Dirty;
        return out;
    }
    if !update {
        out.state = BaseState::Behind;
        return out;
    }
    if !identity_ok(dir) {
        out.state = BaseState::Identity;
        return out;
    }
    let (verb, abort) = if out.published {
        (vec!["merge", "--no-edit", base.as_str()], ["merge", "--abort"])
    } else {
        (vec!["rebase", base.as_str()], ["rebase", "--abort"])
    };
    if git_ok(dir, &verb) {
        out.state = BaseState::Updated;
    } else {
        out.conflicts = git(dir, &["diff", "--name-only", "--diff-filter=U"])
            .map(|s| s.lines().map(str::to_string).collect())
            .unwrap_or_default();
        let _ = git(dir, &abort);
        out.state = BaseState::Conflict;
    }
    out
}

/// CLI entry: print the result (one line, or a JSON envelope) and return the state's exit code.
pub(crate) fn run(update: bool, json: bool) -> i32 {
    let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let r = check(&dir, update);
    if json {
        crate::json_ok(
            "wt-base-check",
            serde_json::json!({
                "state": r.state.name(),
                "base": r.base,
                "behind": r.behind,
                "published": r.published,
                "conflicts": r.conflicts,
            }),
        );
    } else {
        let how = if r.published { "published" } else { "unpublished" };
        let mut line = format!("base-check: {}", r.state.name());
        if !r.base.is_empty() {
            line.push_str(&format!(" ({} behind {}, {how})", r.behind, r.base));
        }
        if !r.conflicts.is_empty() {
            line.push_str(&format!(" — aborted; conflicts in {}", r.conflicts.join(", ")));
        }
        println!("{line}");
    }
    r.state.exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@users.noreply.github.com"])
            .args(args)
            .env("GIT_COMMITTER_EMAIL", "t@users.noreply.github.com")
            .env("GIT_AUTHOR_EMAIL", "t@users.noreply.github.com")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    fn commit(dir: &Path, file: &str, body: &str) {
        fs::write(dir.join(file), body).unwrap();
        sh(dir, &["add", file]);
        sh(dir, &["commit", "-qm", file]);
    }

    /// origin (bare) with main; a clone on branch `feat` one commit ahead; then main advances.
    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin.git");
        let seed = tmp.path().join("seed");
        let work = tmp.path().join("work");
        sh(tmp.path(), &["init", "-q", "--bare", "-b", "main", origin.to_str().unwrap()]);
        sh(tmp.path(), &["clone", "-q", origin.to_str().unwrap(), seed.to_str().unwrap()]);
        sh(&seed, &["checkout", "-qb", "main"]);
        commit(&seed, "a", "1\n");
        sh(&seed, &["push", "-q", "origin", "main"]);
        sh(tmp.path(), &["clone", "-q", origin.to_str().unwrap(), work.to_str().unwrap()]);
        sh(&work, &["config", "user.name", "t"]);
        sh(&work, &["config", "user.email", "t@users.noreply.github.com"]);
        sh(&work, &["checkout", "-qb", "feat"]);
        commit(&work, "b", "1\n");
        commit(&seed, "c", "1\n");
        sh(&seed, &["push", "-q", "origin", "main"]);
        (tmp, seed, work)
    }

    #[test]
    fn level_when_nothing_new_on_main() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, _seed, work) = fixture();
        sh(&work, &["fetch", "-q"]);
        sh(&work, &["rebase", "-q", "origin/main"]);
        assert_eq!(check(&work, false).state, BaseState::Level);
    }

    #[test]
    fn behind_reports_without_touching() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, _seed, work) = fixture();
        let r = check(&work, false);
        assert_eq!((r.state, r.behind, r.published), (BaseState::Behind, 1, false));
    }

    #[test]
    fn dirty_stops_even_with_update() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, _seed, work) = fixture();
        fs::write(work.join("b"), "dirty\n").unwrap();
        assert_eq!(check(&work, true).state, BaseState::Dirty);
    }

    #[test]
    fn unpublished_update_rebases() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, _seed, work) = fixture();
        assert_eq!(check(&work, true).state, BaseState::Updated);
        assert_eq!(git(&work, &["rev-list", "--merges", "--count", "HEAD"]).unwrap(), "0");
        assert_eq!(check(&work, false).state, BaseState::Level);
    }

    #[test]
    fn published_update_merges() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, _seed, work) = fixture();
        sh(&work, &["push", "-q", "origin", "feat"]);
        let r = check(&work, true);
        assert!(r.published);
        assert_eq!(r.state, BaseState::Updated);
        assert_eq!(git(&work, &["rev-list", "--merges", "--count", "HEAD"]).unwrap(), "1");
    }

    #[test]
    fn conflict_aborts_and_names_files() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, seed, work) = fixture();
        commit(&seed, "b", "theirs\n");
        sh(&seed, &["push", "-q", "origin", "main"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        let r = check(&work, true);
        assert_eq!(r.state, BaseState::Conflict);
        assert_eq!(r.conflicts, vec!["b".to_string()]);
        assert_eq!(git(&work, &["rev-parse", "HEAD"]), head);
        assert!(git(&work, &["status", "--porcelain"]).unwrap().is_empty());
    }

    #[test]
    fn detached_head_stops() {
        // Spawns git: hold the env lock so a test swapping PATH cannot hide it.
        let _env = bn_core::test_support::env_lock();
        let (_t, _seed, work) = fixture();
        sh(&work, &["checkout", "-q", "--detach"]);
        assert_eq!(check(&work, true).state, BaseState::Detached);
    }
}
