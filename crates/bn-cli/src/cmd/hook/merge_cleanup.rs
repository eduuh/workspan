//! `workspan hook merge-cleanup`: after a `gh pr merge`, clean up the merged worktree with
//! `workspan wt cleanup`. Port of merge-cleanup.sh. In a pool slot that hands the slot back (the
//! agent's window closes); a conventional worktree is removed outright. Detached, so the hook stays
//! inside its timeout and survives its own window closing.

use super::{command_dir, log_path};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

fn merges(words: &[&str]) -> bool {
    words
        .windows(3)
        .any(|w| (w[0] == "gh" || w[0].ends_with("/gh")) && w[1] == "pr" && w[2] == "merge")
}

/// Only a branch whose own PR is now merged: `gh pr merge <n>` from elsewhere must not clean it.
fn own_pr_merged(dir: &Path) -> bool {
    Command::new("gh")
        .args(["pr", "view", "--json", "state", "-q", ".state"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "MERGED")
}

pub(super) fn run(payload: &Value) {
    if std::env::var("BN_MERGE_CLEANUP_OFF").as_deref() == Ok("1") {
        return;
    }
    let Some(dir) = command_dir(payload, merges) else {
        return;
    };
    if !own_pr_merged(&dir) {
        return;
    }
    super::log_line("merge-cleanup", &dir.display().to_string());
    let (Ok(exe), Ok(log)) = (
        std::env::current_exe(),
        std::fs::OpenOptions::new().append(true).open(log_path("merge-cleanup")),
    ) else {
        return;
    };
    let Ok(err) = log.try_clone() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["wt", "cleanup"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let _ = cmd.spawn();
}

#[cfg(test)]
mod tests {
    use super::merges;

    #[test]
    fn only_gh_pr_merge_triggers() {
        assert!(merges(&["gh", "pr", "merge", "5", "--squash"]));
        assert!(merges(&["/usr/bin/gh", "pr", "merge"]));
        assert!(!merges(&["gh", "pr", "view"]));
        assert!(!merges(&["echo", "pr", "merge"]));
    }
}
