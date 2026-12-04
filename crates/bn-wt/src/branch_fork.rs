//! Cutting a dispatch branch's worktree from a bare clone, forked from an up-to-date base.

/// `git -c safe.bareRepository=all --git-dir <bare> <tail…>`.
pub fn bare_git_args<'a>(bare: &'a str, tail: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["-c", "safe.bareRepository=all", "--git-dir", bare];
    args.extend_from_slice(tail);
    args
}

/// Create a worktree for <branch> at <wt_path> using <bare>. Returns Ok(true) when it created
/// one, Ok(false) when the path already existed. Mirrors the shell primitive: an existing branch
/// is checked out; otherwise a new branch is cut from main.
pub fn create_worktree(
    bare: &std::path::Path,
    wt_path: &std::path::Path,
    branch: &str,
    base: &str,
) -> Result<bool, String> {
    if wt_path.exists() {
        return Ok(false);
    }
    if let Some(parent) = wt_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bare_s = bare.to_string_lossy().to_string();
    let wt_s = wt_path.to_string_lossy().to_string();
    let bare_git = |tail: &[&str]| crate::git::git_command(&bare_git_args(&bare_s, tail)).output();
    let branch_exists = bare_git(&[
        "show-ref",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ])
    .map(|o| o.status.success())
    .unwrap_or(false);
    let out = if branch_exists {
        // Re-dispatch of an existing branch: check it out as-is — no base fork involved.
        bare_git(&["worktree", "add", &wt_s, branch])
    } else {
        // #304: fork the new branch from an *up-to-date* base. A stale local base (not updated
        // after sibling PRs merged on the remote) makes every dispatched branch miss those
        // commits, so its PR comes up CONFLICTING. Fetch `origin/<base>` best-effort (offline is
        // fine — we fall back to the local ref) and prefer forking from `origin/<base>` so the
        // branch starts from current remote base. `-c credential.useHttpPath` mirrors the wt.rs
        // fetch helper so ADO/GCM fetches can derive the org from the URL path.
        let origin_ref = format!("refs/remotes/origin/{base}");
        let _ = bare_git(&[
            "-c",
            "credential.useHttpPath=true",
            "fetch",
            "origin",
            &format!("refs/heads/{base}:{origin_ref}"),
        ]);
        let origin_exists = bare_git(&["show-ref", "--verify", "--quiet", &origin_ref])
            .map(|o| o.status.success())
            .unwrap_or(false);
        let count = |range: &str| -> u32 {
            bare_git(&["rev-list", "--count", range])
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .parse::<u32>()
                        .ok()
                })
                .unwrap_or(0)
        };
        let (behind, ahead) = if origin_exists {
            (
                count(&format!("refs/heads/{base}..{origin_ref}")),
                count(&format!("{origin_ref}..refs/heads/{base}")),
            )
        } else {
            (0, 0)
        };
        let (start, warn) = dispatch_fork_ref(base, origin_exists, behind, ahead);
        if let Some(w) = warn {
            eprintln!("workspan dispatch: {w}");
        }
        bare_git(&["worktree", "add", "-b", branch, &wt_s, &start])
    }
    .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(true)
}

/// Decide the start ref for a freshly-forked dispatch branch, plus any advisory warning, from the
/// observed relationship between the local base and `origin/<base>` (#304, #456). `origin_exists`
/// is whether the `origin/<base>` remote-tracking ref resolved (false when offline or the base is
/// local-only). `behind` = commits `origin/<base>` has that the local base lacks; `ahead` =
/// commits the local base has that `origin/<base>` lacks.
///
/// A fresh dispatch branch should start from the repo's *current* remote base whenever origin is
/// reachable — a stale or **diverged** local base is exactly what makes the branch miss merged
/// sibling work and its PR come up CONFLICTING. So fork from `origin/<base>` unless:
///   - origin is unavailable (offline / local-only base) — fall back to the local base; or
///   - the local base is *purely ahead* (`ahead > 0 && behind == 0`) — it's a clean superset of
///     `origin/<base>` (contains it plus unpushed commits), so keep it rather than silently drop
///     that local work (#304).
///
/// The diverged case (`behind > 0 && ahead > 0`) — a squash-merge or a rewritten remote leaves the
/// local base with both missing and extra commits — now forks from `origin/<base>` too (#456): the
/// extra local-base commits are drift on a mirror's local `main`, and carrying them is what forced
/// the "its PR may need a rebase" fallback on a rarely-updated second repo.
pub fn dispatch_fork_ref(
    base: &str,
    origin_exists: bool,
    behind: u32,
    ahead: u32,
) -> (String, Option<String>) {
    // Offline / local-only base: nothing fresher to fork from.
    if !origin_exists {
        return (base.to_string(), None);
    }
    // Purely ahead: the local base already contains origin/<base> plus unpushed commits, so it's a
    // clean superset — keep it rather than drop that local work. Not stale, so no warning.
    if ahead > 0 && behind == 0 {
        return (base.to_string(), None);
    }
    // Otherwise fork from the CURRENT remote base.
    let warn = match (behind, ahead) {
        (0, _) => None,
        (b, 0) => Some(format!(
            "local {base} was {b} commit(s) behind origin/{base} — forking from origin/{base} \
             so this branch starts from current {base}"
        )),
        (b, a) => Some(format!(
            "local {base} had diverged from origin/{base} ({b} behind, {a} ahead) — forking from \
             origin/{base} so this branch starts from current {base} ({a} local-only commit(s) \
             on {base} left behind)"
        )),
    };
    (format!("origin/{base}"), warn)
}
