//! Local branches whose PR merged but which no worktree holds any more (t88).
//!
//! `cleanup` and `reap` delete a branch only as part of removing its worktree. A branch whose
//! worktree went some other way (a pool slot handed back, `git worktree remove`, another host)
//! is never looked at again, so they pile up — squash merges also keep git from ever calling them
//! merged. This sweep deletes such a branch only on the same proof cleanup uses: its local tip is
//! a merged PR's head, or an ancestor of one, so every commit on it shipped.

use super::*;

/// Branches in `bare` that are safe to delete, each with the merged head that proves it. Skips the
/// default branch, reserved names, and anything checked out in a worktree. `merged` maps a branch
/// name to the head SHAs of its merged PRs.
pub fn stale_branches(bare: &Path, merged: &HashMap<String, Vec<String>>) -> Vec<(String, String)> {
    let bare_s = bare.to_string_lossy();
    let default = git_out(&["--git-dir", &bare_s, "symbolic-ref", "--short", "HEAD"])
        .unwrap_or_else(|| "main".to_string());
    let held = checked_out_branches(
        &git_out(&["--git-dir", &bare_s, "worktree", "list", "--porcelain"]).unwrap_or_default(),
    );
    let refs = git_out(&[
        "--git-dir",
        &bare_s,
        "for-each-ref",
        "--format=%(refname:short) %(objectname)",
        "refs/heads",
    ])
    .unwrap_or_default();
    let mut out = Vec::new();
    for line in refs.lines() {
        let Some((branch, tip)) = line.trim().split_once(' ') else {
            continue;
        };
        if branch == default || held.contains(branch) || bn_core::agent::is_reserved_branch(branch)
        {
            continue;
        }
        let heads = merged.get(branch).map(Vec::as_slice).unwrap_or_default();
        let proof = heads.iter().find(|head| {
            head.as_str() == tip
                || crate::git::git_ok(&[
                    "--git-dir",
                    &bare_s,
                    "merge-base",
                    "--is-ancestor",
                    tip,
                    head,
                ])
        });
        if let Some(head) = proof {
            out.push((branch.to_string(), head.clone()));
        }
    }
    out
}

/// Branch names checked out in any worktree, from `git worktree list --porcelain`.
fn checked_out_branches(porcelain: &str) -> std::collections::HashSet<String> {
    porcelain
        .lines()
        .filter_map(|l| l.strip_prefix("branch refs/heads/"))
        .map(str::to_string)
        .collect()
}

/// Merged-PR heads keyed by branch name. GitHub answers in one call per repo; ADO has no cheap
/// bulk query here, so it asks per candidate branch. Any error yields an empty map, which deletes
/// nothing.
fn merged_heads(bare: &Path, remote: &Remote) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    match remote {
        Remote::GitHub { slug } => {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Row {
                head_ref_name: String,
                head_ref_oid: String,
            }
            let rows = bn_core::runner::gh_json::<Vec<Row>>(
                &bn_core::runner::RealRunner,
                &[
                    "pr",
                    "list",
                    "--repo",
                    slug,
                    "--state",
                    "merged",
                    "--limit",
                    "1000",
                    "--json",
                    "headRefName,headRefOid",
                ],
            )
            .unwrap_or_default();
            for r in rows {
                map.entry(r.head_ref_name).or_default().push(r.head_ref_oid);
            }
        }
        Remote::Ado { .. } => {
            let refs = git_out(&[
                "--git-dir",
                &bare.to_string_lossy(),
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads",
            ])
            .unwrap_or_default();
            for branch in refs.lines().map(str::trim).filter(|b| !b.is_empty()) {
                let heads = merged_pr_heads(remote, branch);
                if !heads.is_empty() {
                    map.insert(branch.to_string(), heads);
                }
            }
        }
        Remote::Other => {}
    }
    map
}

/// Sweep every bare in `bares`: report (dry run) or delete the stale branches. Returns
/// `(candidates, deleted)`.
pub fn sweep_stale_branches(bares: &[PathBuf], execute: bool) -> (u32, u32) {
    let (mut candidates, mut deleted) = (0u32, 0u32);
    for bare in bares {
        let remote = remote_for(bare);
        if remote == Remote::Other {
            continue;
        }
        let repo = repo_name(bare);
        let merged = merged_heads(bare, &remote);
        if merged.is_empty() {
            continue;
        }
        for (branch, head) in stale_branches(bare, &merged) {
            candidates += 1;
            let short = &head[..head.len().min(10)];
            if !execute {
                println!("would delete branch {repo}/{branch} (merged PR @ {short})");
            } else if run_git(&[
                "--git-dir",
                &bare.to_string_lossy(),
                "branch",
                "-D",
                &branch,
            ]) {
                cprintln!("{GREEN}deleted branch {repo}/{branch} (merged PR @ {short}){NC}");
                deleted += 1;
            } else {
                cprintln!("{YELLOW}skip branch {repo}/{branch} — delete failed{NC}");
            }
        }
    }
    (candidates, deleted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        if dir.extension().is_some_and(|ext| ext == "git") {
            cmd.arg("--git-dir").arg(dir);
        }
        let out = cmd
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(wt: &Path, msg: &str) -> String {
        git(wt, &["commit", "-q", "--allow-empty", "-m", msg]);
        git(wt, &["rev-parse", "HEAD"])
    }

    #[test]
    fn only_unheld_branches_whose_tip_shipped_are_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("r.git");
        git(
            tmp.path(),
            &["init", "-q", "--bare", "--initial-branch=main", "r.git"],
        );
        let main_wt = tmp.path().join("main");
        git(
            &bare,
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "main",
                main_wt.to_str().unwrap(),
            ],
        );
        commit(&main_wt, "root");

        let mk = |name: &str| {
            git(&main_wt, &["checkout", "-q", "-b", name, "main"]);
            let tip = commit(&main_wt, name);
            git(&main_wt, &["checkout", "-q", "main"]);
            tip
        };
        let shipped = mk("shipped");
        let behind = mk("behind"); // local tip is an ancestor of what merged
        git(&main_wt, &["checkout", "-q", "behind"]);
        let behind_head = commit(&main_wt, "pushed from elsewhere");
        git(&main_wt, &["reset", "-q", "--hard", &behind]);
        git(&main_wt, &["checkout", "-q", "main"]);
        let past = mk("past-merge"); // commits after the merged head never shipped
        git(&main_wt, &["checkout", "-q", "past-merge"]);
        commit(&main_wt, "unshipped");
        git(&main_wt, &["checkout", "-q", "main"]);
        let held = mk("held");
        let held_wt = tmp.path().join("held");
        git(
            &bare,
            &["worktree", "add", "-q", held_wt.to_str().unwrap(), "held"],
        );
        mk("no-pr");

        let merged: HashMap<String, Vec<String>> = [
            ("shipped", shipped.clone()),
            ("behind", behind_head.clone()),
            ("past-merge", past),
            ("held", held),
        ]
        .into_iter()
        .map(|(b, h)| (b.to_string(), vec![h]))
        .collect();

        let mut got = stale_branches(&bare, &merged);
        got.sort();
        assert_eq!(
            got,
            vec![
                ("behind".to_string(), behind_head),
                ("shipped".to_string(), shipped)
            ]
        );
    }

    #[test]
    fn porcelain_lists_only_checked_out_branches() {
        let p = "worktree /a\nHEAD 1\nbranch refs/heads/x\n\nworktree /b\nHEAD 2\ndetached\n";
        let got = checked_out_branches(p);
        assert_eq!(got.len(), 1);
        assert!(got.contains("x"));
    }
}
