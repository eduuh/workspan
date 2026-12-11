//! `workspan wt stow-check`: is this worktree safe to reset, compact or hand off? The mechanical
//! half of the stow skill, one line per check (`ok`, `info` or `block`), exit 1 when anything
//! blocks. Port of stow-check.sh. Read-only: judging whether the work meets its criteria stays with
//! the agent.

use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq)]
struct Facts {
    dirty: usize,
    unpushed: usize,
    /// `workspan plan next`, None when there is no active plan.
    plan_next: Option<String>,
    /// The first line of `workspan discover`.
    task: Option<String>,
    /// `entire status`: (exit ok, first non-blank line), None when entire is not installed.
    capture: Option<(bool, String)>,
}

fn output(cmd: &mut Command) -> Option<(bool, String)> {
    let o = cmd.stdin(Stdio::null()).output().ok()?;
    let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&o.stderr));
    Some((o.status.success(), text))
}

fn count_lines(dir: &Path, args: &[&str]) -> usize {
    output(Command::new("git").arg("-C").arg(dir).args(args))
        .map_or(0, |(_, t)| t.lines().filter(|l| !l.trim().is_empty()).count())
}

fn gather(dir: &Path) -> Facts {
    let workspan = |args: &[&str]| {
        let exe = std::env::current_exe().ok()?;
        let o = Command::new(exe)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let capture = output(Command::new("entire").arg("status").current_dir(dir)).map(|(ok, t)| {
        let first = t.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
        (ok, first.to_string())
    });
    Facts {
        dirty: count_lines(dir, &["status", "--porcelain"]),
        unpushed: count_lines(dir, &["log", "--oneline", "HEAD", "--not", "--remotes"]),
        plan_next: workspan(&["plan", "next"]),
        task: workspan(&["discover"]).and_then(|t| t.lines().next().map(str::to_string)),
        capture,
    }
}

fn report(f: &Facts) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    out.push(if f.dirty > 0 {
        ("block", format!("{} uncommitted file(s) — commit or record them", f.dirty))
    } else {
        ("ok", "worktree clean".to_string())
    });
    out.push(if f.unpushed > 0 {
        ("block", format!("{} commit(s) on no remote — push them", f.unpushed))
    } else {
        ("ok", "every commit is on a remote".to_string())
    });
    out.push(match &f.plan_next {
        Some(n) if n.starts_with("done") => ("ok", format!("plan: {n}")),
        Some(n) => (
            "info",
            format!("plan: step {n} still open — record it on the task if it stays undone"),
        ),
        None => ("info", "no active plan".to_string()),
    });
    if let Some(t) = f.task.as_ref().filter(|t| !t.is_empty()) {
        out.push(("info", format!("task: {t}")));
    }
    out.push(match &f.capture {
        None => ("block", "capture: entire is not installed — this session is not saved".into()),
        Some((ok, first)) => {
            let l = first.to_lowercase();
            let broken = ["not set up", "disabled", "error", "fail"]
                .iter()
                .any(|w| l.contains(w));
            if !ok || broken {
                ("block", format!("capture: {first} — this session may not be saved"))
            } else {
                ("ok", format!("capture: {first}"))
            }
        }
    });
    out
}

pub(crate) fn run(json: bool) -> i32 {
    let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let lines = if Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["rev-parse", "--git-dir"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        report(&gather(&dir))
    } else {
        vec![("block", "not in a git worktree".to_string())]
    };
    let blocked = lines.iter().any(|(level, _)| *level == "block");
    if json {
        let checks: Vec<_> = lines
            .iter()
            .map(|(level, text)| serde_json::json!({ "level": level, "text": text }))
            .collect();
        crate::json_ok("wt-stow-check", serde_json::json!({ "blocked": blocked, "checks": checks }));
    } else {
        for (level, text) in &lines {
            println!("{level:<5}  {text}");
        }
    }
    i32::from(blocked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            dirty: 0,
            unpushed: 0,
            plan_next: Some("2/3 write it".into()),
            task: Some("r/b: thing".into()),
            capture: Some((true, "capturing to private remote".into())),
        }
    }

    fn blocks(f: &Facts) -> usize {
        report(f).iter().filter(|(l, _)| *l == "block").count()
    }

    #[test]
    fn a_clean_pushed_captured_worktree_is_safe() {
        let r = report(&facts());
        assert_eq!(blocks(&facts()), 0);
        assert!(r.iter().any(|(_, t)| t == "plan: step 2/3 write it still open — record it on the task if it stays undone"));
        assert!(r.iter().any(|(_, t)| t == "task: r/b: thing"));
    }

    #[test]
    fn dirty_unpushed_or_uncaptured_each_block() {
        let f = Facts {
            dirty: 1,
            unpushed: 1,
            capture: Some((true, "not set up".into())),
            ..facts()
        };
        assert_eq!(blocks(&f), 3);
        assert_eq!(blocks(&Facts { capture: None, ..facts() }), 1);
        assert_eq!(blocks(&Facts { capture: Some((false, "x".into())), ..facts() }), 1);
    }

    #[test]
    fn counts_come_from_git() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(d)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "local"]);
        std::fs::write(d.join("f"), "x").unwrap();
        assert_eq!(count_lines(d, &["status", "--porcelain"]), 1);
        assert_eq!(count_lines(d, &["log", "--oneline", "HEAD", "--not", "--remotes"]), 1);
    }
}
