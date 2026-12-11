//! commit-privacy as a command: `workspan wt noreply <git args…>` runs git with author and
//! committer pinned to the noreply address; `workspan wt noreply check` fails when an unpublished
//! commit carries any other address. Port of git-noreply and noreply-gate.sh.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

const NOREPLY_DOMAIN: &str = "@users.noreply.github.com";

/// The address to pin: BN_NOREPLY_EMAIL, else the user's GitHub noreply.
fn noreply_email() -> String {
    std::env::var("BN_NOREPLY_EMAIL")
        .ok()
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "31909722+eduuh@users.noreply.github.com".to_string())
}

/// Every commit this repo would publish — reachable from HEAD, on no remote yet — must carry a
/// noreply author and committer as stored (%ae/%ce, not mailmap). Commits already on a remote are
/// not ours to judge, and only GitHub origins are gated. Err holds the short shas, never the
/// addresses.
pub(crate) fn gate(dir: &Path) -> Result<(), Vec<String>> {
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    if !git(&["remote", "get-url", "origin"]).is_some_and(|u| u.contains("github.com")) {
        return Ok(());
    }
    let log = git(&["log", "--format=%h %ae %ce", "HEAD", "--not", "--remotes"]).unwrap_or_default();
    let bad: Vec<String> = log
        .lines()
        .filter_map(|l| {
            let mut f = l.split(' ');
            let (sha, ae, ce) = (f.next()?, f.next()?, f.next()?);
            (!ae.ends_with(NOREPLY_DOMAIN) || !ce.ends_with(NOREPLY_DOMAIN)).then(|| sha.to_string())
        })
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad)
    }
}

/// The gate's failure line, as autopush, draft-pr and `check` print it.
pub(crate) fn gate_message(bad: &[String]) -> String {
    format!(
        "noreply gate: unpublished commit(s) with a non-noreply address: {}",
        bad.join(" ")
    )
}

/// An `--author` that is not the noreply address would put another identity on the commit.
fn foreign_author(args: &[String], email: &str) -> bool {
    let pinned = format!("<{email}>");
    args.iter().any(|a| {
        a == "--author" || (a.starts_with("--author=") && !a.contains(&pinned))
    })
}

pub(crate) fn run(args: Vec<String>) -> i32 {
    if args.first().map(String::as_str) == Some("check") {
        let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
        return match gate(&dir) {
            Ok(()) => 0,
            Err(bad) => {
                eprintln!("{}", gate_message(&bad));
                1
            }
        };
    }
    if args.is_empty() {
        eprintln!("usage: workspan wt noreply <git args...> | workspan wt noreply check");
        return 2;
    }
    let email = noreply_email();
    if foreign_author(&args, &email) {
        eprintln!("git-noreply: refusing --author that is not the noreply address");
        return 1;
    }
    let err = Command::new("git")
        .env("GIT_AUTHOR_EMAIL", &email)
        .env("GIT_COMMITTER_EMAIL", &email)
        .arg("-c")
        .arg(format!("user.email={email}"))
        .args(&args)
        .exec();
    eprintln!("git-noreply: could not run git: {err}");
    127
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(dir: &Path, args: &[&str], email: &str) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_EMAIL", email)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo(origin: &str) -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        sh(t.path(), &["init", "-q"], "x@y");
        sh(t.path(), &["remote", "add", "origin", origin], "x@y");
        t
    }

    #[test]
    fn a_private_unpublished_commit_fails_the_gate_by_sha_only() {
        let t = repo("https://github.com/o/r.git");
        sh(t.path(), &["commit", "-q", "--allow-empty", "-m", "a"], "1+u@users.noreply.github.com");
        assert_eq!(gate(t.path()), Ok(()));
        sh(t.path(), &["commit", "-q", "--allow-empty", "-m", "b"], "private@example.com");
        let bad = gate(t.path()).unwrap_err();
        assert_eq!(bad.len(), 1);
        assert!(!gate_message(&bad).contains("private@example.com"));
    }

    #[test]
    fn other_hosts_are_not_gated() {
        let t = repo("https://dev.azure.com/o/p/_git/r");
        sh(t.path(), &["commit", "-q", "--allow-empty", "-m", "b"], "private@example.com");
        assert_eq!(gate(t.path()), Ok(()));
    }

    #[test]
    fn only_the_noreply_author_is_accepted() {
        let e = "1+u@users.noreply.github.com";
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(foreign_author(&args(&["commit", "--author=A <a@b.c>"]), e));
        assert!(foreign_author(&args(&["commit", "--author", "A <a@b.c>"]), e));
        assert!(!foreign_author(&args(&["commit", &format!("--author=U <{e}>")]), e));
        assert!(!foreign_author(&args(&["commit", "-m", "x"]), e));
    }
}
