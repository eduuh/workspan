//! `workspan agent finish "<summary>" [--title T] [--attn <id>]`: the mechanical end of a
//! code-changing task — push, find or open the PR, report done. Port of finish.sh.
//!
//! Dispatched agent: PR, then `agent done --pr`; refuses without commits (a non-PR finish is a
//! judgment call). With `--attn <id>`: with commits, PR plus `attn done --link`; without,
//! `attn done --notes` only. Uncommitted work is refused: committing, and the message, are the
//! agent's. The PR comes from `pr draft` (noreply gate, idempotent, GitHub only).

use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn run(summary: String, title: Option<String>, attn: Option<String>) -> i32 {
    let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let workspan = |args: &[&str]| {
        std::env::current_exe().is_ok_and(|exe| {
            Command::new(exe).args(args).status().is_ok_and(|s| s.success())
        })
    };
    match finish(&dir, &summary, title, attn.as_deref(), crate::cmd::pr_draft::draft, workspan) {
        Ok(()) => 0,
        Err(msg) => {
            eprintln!("finish: {msg}");
            1
        }
    }
}

type Draft = fn(&Path, Option<String>) -> Result<Option<String>, String>;

fn finish(
    dir: &Path,
    summary: &str,
    title: Option<String>,
    attn: Option<&str>,
    draft: Draft,
    workspan: impl Fn(&[&str]) -> bool,
) -> Result<(), String> {
    if !git(dir, &["status", "--porcelain"]).is_some_and(|s| s.is_empty()) {
        return Err("uncommitted changes — commit them (conventional message) first".into());
    }
    git(dir, &["fetch", "-q", "origin"]).ok_or("git fetch origin failed")?;
    let base = git(dir, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .unwrap_or_else(|| "origin/main".to_string());
    let ahead = git(dir, &["rev-list", "--count", &format!("{base}..HEAD")])
        .ok_or_else(|| format!("cannot count commits ahead of {base}"))?;
    let done = |args: &[&str]| {
        workspan(args)
            .then_some(())
            .ok_or_else(|| format!("workspan {} failed", args[..2].join(" ")))
    };

    if ahead == "0" {
        let id = attn.ok_or_else(|| {
            format!("no commits ahead of {base} — use agent done --report-only or --failed")
        })?;
        return done(&["attn", "done", id, "--notes", summary]);
    }
    let url = draft(dir, title)?.ok_or("no PR opened (origin is not GitHub) — open it by hand")?;
    let unpushed = git(dir, &["log", "--oneline", "@{u}..HEAD"]).is_some_and(|l| !l.is_empty());
    if unpushed {
        git(dir, &["push", "-q"]).ok_or("git push failed")?;
    }
    println!("finish: {url}");
    match attn {
        Some(id) => done(&["attn", "done", id, "--link", &url, "--notes", summary]),
        None => done(&["agent", "done", "--summary", summary, "--pr", &url]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::process::Stdio;

    fn sh(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .stdin(Stdio::null())
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A clone on a pushed feature branch, level with origin/main. Callers hold `env_lock()`:
    /// `git` is found on `PATH`, which other tests replace with a git-less stub dir under it.
    fn clone() -> (tempfile::TempDir, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let bare = t.path().join("o.git");
        let w = t.path().join("w");
        sh(t.path(), &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
        sh(t.path(), &["clone", "-q", bare.to_str().unwrap(), w.to_str().unwrap()]);
        sh(&w, &["checkout", "-q", "-b", "main"]);
        sh(&w, &["commit", "-q", "--allow-empty", "-m", "base"]);
        sh(&w, &["push", "-q", "-u", "origin", "main"]);
        sh(&w, &["remote", "set-head", "origin", "main"]);
        sh(&w, &["checkout", "-q", "-b", "feat"]);
        sh(&w, &["push", "-q", "-u", "origin", "feat"]);
        (t, w)
    }

    fn fake_pr(_: &Path, _: Option<String>) -> Result<Option<String>, String> {
        Ok(Some("https://github.com/x/y/pull/9".into()))
    }

    fn run_finish(w: &Path, attn: Option<&str>) -> (Result<(), String>, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let r = finish(w, "did x", None, attn, fake_pr, |a: &[&str]| {
            calls.borrow_mut().push(a.join(" "));
            true
        });
        (r, calls.into_inner())
    }

    #[test]
    fn uncommitted_work_is_refused() {
        let _env = bn_core::test_support::env_lock();
        let (_t, w) = clone();
        std::fs::write(w.join("f"), "x").unwrap();
        let (r, calls) = run_finish(&w, Some("a1"));
        assert!(r.unwrap_err().contains("uncommitted"));
        assert!(calls.is_empty());
    }

    #[test]
    fn attn_without_commits_reports_notes_only() {
        let _env = bn_core::test_support::env_lock();
        let (_t, w) = clone();
        let (r, calls) = run_finish(&w, Some("a1"));
        assert_eq!(r, Ok(()));
        assert_eq!(calls, ["attn done a1 --notes did x"]);
    }

    #[test]
    fn agent_without_commits_is_refused() {
        let _env = bn_core::test_support::env_lock();
        let (_t, w) = clone();
        let (r, _) = run_finish(&w, None);
        assert!(r.unwrap_err().contains("report-only"));
    }

    #[test]
    fn agent_with_commits_pushes_and_reports_the_pr() {
        let _env = bn_core::test_support::env_lock();
        let (_t, w) = clone();
        sh(&w, &["commit", "-q", "--allow-empty", "-m", "feat: x"]);
        let (r, calls) = run_finish(&w, None);
        assert_eq!(r, Ok(()));
        assert_eq!(calls, ["agent done --summary did x --pr https://github.com/x/y/pull/9"]);
        assert_eq!(git(&w, &["log", "--oneline", "@{u}..HEAD"]).as_deref(), Some(""));
    }
}
