//! Worktree teardown for `wt`: `cleanup` (worktree+note+tmux), `reap`, and the
//! top-level `workspan reset` / `workspan rename` flows. Moved verbatim from the former
//! wt.rs god file (issue #351).

use super::local_commits::local_only_commits;
use super::*;

/// A best-effort desktop toast when a worktree is auto-reclaimed by a background sweep, so a tmux
/// window disappearing is *explained* rather than mistaken for a killed process. No work is ever
/// lost: a merged worktree's code is on `main`.
fn announce_reap(name: &str, reason: &str) {
    let body = match reason {
        "merged PR" => "PR merged — worktree reclaimed; the code is on main.",
        "idle" => "Idle two weeks — checkout reclaimed; the branch is kept (wt add to restore).",
        _ => "Worktree reclaimed by the cleanup sweep.",
    };
    // Lifecycle: the sweep already did the work and nothing was lost, so under the default bar
    // this explains a vanished tmux window in `workspan notify status` rather than interrupting.
    crate::toast::toast(
        crate::toast::Class::Lifecycle,
        &format!("wt:{name}:reclaimed"),
        "wt",
        &format!("workspan: reclaimed {name}"),
        body,
    );
}

// --- cleanup (the worktree+note+tmux teardown) -----------------------------

/// The bare repos a `--all` sweep covers: only the repo the cwd sits in, so a sweep started from a
/// worktree never reaches into another repo's checkouts. `all_repos`, or a cwd outside any managed
/// repo (the cron), widens it to every bare repo — the same rule `workspan wt prune` follows.
pub fn sweep_bares(bare_dir: &Path, all_repos: bool) -> Vec<PathBuf> {
    if !all_repos {
        if let Some(bare) = find_bare_repo(&cwd()) {
            return vec![bare];
        }
    }
    bare_repos(bare_dir)
}

pub fn cmd_cleanup(
    cfg: &Config,
    all: bool,
    all_repos: bool,
    force: bool,
    worktree: Option<String>,
) -> bool {
    let (bare_dir, worktree_dir) = layout(cfg);
    if all || all_repos {
        return cleanup_all(cfg, &bare_dir, &sweep_bares(&bare_dir, all_repos), force);
    }
    let wt_path = match worktree {
        None => cwd(),
        Some(t) => abs_worktree(&t, &worktree_dir),
    };
    if !wt_path.is_dir() {
        ceprintln!("{RED}Worktree not found: {}{NC}", wt_path.display());
        return false;
    }
    cleanup_one(cfg, &wt_path, &worktree_dir, force).is_ok()
}

pub fn cleanup_all(cfg: &Config, bare_dir: &Path, bares: &[PathBuf], force: bool) -> bool {
    let (_, worktree_dir) = layout(cfg);
    let (mut cleaned, mut skipped) = (0, 0);
    for bare in bares {
        let remote = remote_for(bare);
        if remote == Remote::Other {
            continue; // not a hosted repo we can check PR state for
        }
        let slug = remote.label();
        for wt in list_worktree_and_slot_paths(bare_dir, Some(bare)) {
            let wt_path = PathBuf::from(&wt);
            let Some(branch) = checked_out_branch(&wt) else {
                continue;
            };
            if bn_core::agent::is_reserved_branch(&branch) {
                continue;
            }
            let state = pr_state(&remote, &branch);
            if state == "MERGED" {
                if let Some(held) = workspace_hold(cfg, &wt_path, false, false) {
                    match held {
                        Ok(()) => cleaned += 1,
                        Err(()) => skipped += 1,
                    }
                    continue;
                }
                // A slot is always handed back, never removed — even under `--force`, which would
                // otherwise send it to `cleanup_one` and delete a warm checkout from the pool.
                if let Some(slot) = crate::wt_pool::pool_slot_root(&wt_path) {
                    // Merged is confirmed, so a slot left dirty or held by a finished agent is
                    // rescued (committed onto its branch) and returned instead of pinned forever.
                    let outcome = crate::wt_pool::release_merged_slot(cfg, &slot);
                    if let Some(msg) = outcome.message() {
                        println!("{msg}");
                    }
                    match outcome {
                        crate::wt_pool::SlotRelease::Returned { .. }
                        | crate::wt_pool::SlotRelease::NotLeased { .. } => cleaned += 1,
                        _ => skipped += 1,
                    }
                } else if cleanup_one(cfg, &wt_path, &worktree_dir, force).is_ok() {
                    cleaned += 1;
                } else {
                    skipped += 1;
                }
            } else {
                let label = if state == "NONE" {
                    "no PR".to_string()
                } else {
                    state
                };
                cprintln!("{YELLOW}Skip {slug}/{branch} ({label}){NC}");
                skipped += 1;
            }
        }
    }
    cprintln!("{GREEN}Cleaned {cleaned}, skipped {skipped}{NC}");
    true
}

/// Reap worktrees whose work is DONE and safe to remove: worktrees with a merged PR.
/// Dry-run unless `execute`. Default target: current worktree; `all` sweeps the current repo and
/// `all_repos` every bare repo (see [`sweep_bares`]).
pub fn cmd_reap(cfg: &Config, all: bool, all_repos: bool, execute: bool) -> bool {
    let (bare_dir, worktree_dir) = layout(cfg);
    let paths: Vec<PathBuf> = if all || all_repos {
        sweep_bares(&bare_dir, all_repos)
            .iter()
            .flat_map(|bare| list_worktree_paths(&bare_dir, Some(bare)))
            .map(PathBuf::from)
            .collect()
    } else {
        vec![cwd()]
    };
    // One process-table pass for the whole sweep: `lsof` is expensive enough that doing it per
    // worktree would make `--all` crawl. Empty when the tool is missing, which the scratch policy
    // treats as "can't tell" and covers with its grace window.
    let cwds = crate::reap::process_cwds();
    let (mut reaped, mut candidates) = (0u32, 0u32);
    // What this pass actually removed, for the one attention summary at the end.
    let mut removed_names: Vec<String> = Vec::new();
    for wt_path in paths {
        if !wt_path.is_dir() {
            continue;
        }
        let name = wt_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A pipeline scratch checkout is detached and note-less, so the branch-based path below
        // can't see it at all. Route it through its own policy and its own (plain `git worktree
        // remove`) disposal — no note to close, no branch to delete, no pool lease to hand back.
        if bn_core::scratch_gc::is_scratch_dir(&name) {
            if let Some(removed) = reap_scratch(&wt_path, &name, &cwds, execute) {
                candidates += 1;
                reaped += u32::from(removed);
                if removed {
                    removed_names.push(format!("{name} (leaked scratch)"));
                }
            }
            continue;
        }
        let Some((reason, force)) = reap_reason(&wt_path) else {
            // Not done — but abandoned? Two idle weeks reclaim the checkout, never the branch.
            if let Some(removed) = reap_idle(&wt_path, &name, &cwds, execute) {
                candidates += 1;
                reaped += u32::from(removed);
                if removed {
                    removed_names.push(format!("{name} (idle 2w+, branch kept)"));
                }
            }
            continue;
        };
        // A workspace member whose siblings' PRs are still open is not done, merged or not.
        if let crate::wt_pool::workspace::Gate::Waiting { name: ws, pending } =
            crate::wt_pool::workspace::gate(&wt_path)
        {
            println!(
                "hold {name} (workspace {ws} waiting on {})",
                pending.join(", ")
            );
            continue;
        }
        candidates += 1;
        if execute {
            if cleanup_one_for_reap(cfg, &wt_path, &worktree_dir, force).is_ok() {
                cprintln!("{GREEN}reaped {name} ({reason}){NC}");
                announce_reap(&name, &reason);
                reaped += 1;
                removed_names.push(format!("{name} ({reason})"));
            } else {
                // Say which gate refused. "removal failed" sent people to `--force`, which is the
                // one thing that must not happen here: the usual cause is a dirty tree, and the
                // gate that stopped the removal is the gate protecting their uncommitted work.
                let why = if dirty_count(&wt_path.to_string_lossy()) > 0 {
                    "uncommitted changes — commit or stash first"
                } else {
                    "removal failed"
                };
                cprintln!("{YELLOW}skip {name} — {why}{NC}");
            }
        } else {
            println!("would reap {name} ({reason})");
        }
    }
    // Branches left behind once their worktree is gone (t88): same merged-PR proof, same dry run.
    if all || all_repos {
        let (found, deleted) = sweep_stale_branches(&sweep_bares(&bare_dir, all_repos), execute);
        if found > 0 && execute {
            cprintln!("{GREEN}deleted {deleted}/{found} merged branch(es){NC}");
        } else if found > 0 {
            println!("{found} merged branch(es) — pass --yes to delete");
        }
    }
    attn_reap_summary(&removed_names);
    if candidates == 0 {
        println!("nothing to reap (no done + safe worktree)");
    } else if execute {
        cprintln!("{GREEN}reaped {reaped}/{candidates}{NC}");
    } else {
        println!("{candidates} reapable — pass --yes to reap");
    }
    true
}

/// One `info` attention item per sweep that removed something, listing only what it removed — so a
/// worktree that vanished overnight is explained on the board. Nothing reaped, nothing raised.
fn attn_reap_summary(removed: &[String]) {
    if removed.is_empty() {
        return;
    }
    let title = format!("wt reap: reclaimed {} worktree(s)", removed.len());
    let detail = removed.join("\n");
    let _ = bn_core::attention::add_new(
        &bn_core::attention::NewAttn {
            source: "wt-reap",
            title: &title,
            severity: "info",
            detail: Some(&detail),
            ..Default::default()
        },
        &today(),
    );
}

/// Seconds since `path` was last modified, or `0` when that can't be read. Zero reads as brand new
/// to [`bn_core::scratch_gc::classify`], so an unreadable mtime protects the worktree instead of
/// exposing it.
fn age_secs(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

/// Seconds since the newest activity in a branch worktree: its HEAD reflog (every commit, checkout,
/// reset or rebase appends to it), its last commit, and its directory. `0` when none can be read,
/// which reads as fresh to [`bn_core::idle_gc::classify`].
fn idle_secs(wt_path: &Path) -> i64 {
    let wt = wt_path.to_string_lossy();
    let mut ages = vec![age_secs(wt_path)];
    if let Some(git_dir) = git_out(&["-C", &wt, "rev-parse", "--absolute-git-dir"]) {
        let reflog = Path::new(git_dir.trim()).join("logs/HEAD");
        if reflog.is_file() {
            ages.push(age_secs(&reflog));
        }
    }
    if let Some(ct) = git_out(&["-C", &wt, "log", "-1", "--format=%ct"])
        .and_then(|s| s.trim().parse::<i64>().ok())
    {
        ages.push((bn_core::util::now_epoch_secs() - ct).max(0));
    }
    ages.into_iter().min().unwrap_or(0)
}

/// Reclaim a branch worktree idle for two weeks (see [`bn_core::idle_gc`]).
///
/// Returns `None` when the policy keeps it, `Some(removed)` when it is a candidate. Only the
/// checkout goes — a plain `git worktree remove` without `--force`, so git itself refuses anything
/// dirty — and the branch stays, so `wt add <branch>` restores it. Pool slots are left to
/// `wt pool prune`.
fn reap_idle(
    wt_path: &Path,
    name: &str,
    cwds: &[(i32, std::path::PathBuf)],
    execute: bool,
) -> Option<bool> {
    if crate::wt_pool::pool_slot_root(wt_path).is_some() {
        return None;
    }
    let wt = wt_path.to_string_lossy();
    let branch = checked_out_branch(&wt)?;
    if bn_core::agent::is_reserved_branch(&branch) {
        return None;
    }
    let prefix = wt_path.join("");
    let occupied = cwds.iter().any(|(_, cwd)| cwd.starts_with(&prefix))
        || !tmux_windows_for(wt_path, &branch).is_empty();
    let obs = bn_core::idle_gc::IdleObservation {
        occupied,
        dirty_files: dirty_count(&wt),
        local_only_commits: local_only_commits(wt_path),
        idle_secs: idle_secs(wt_path),
    };
    if !bn_core::idle_gc::classify(&obs, bn_core::idle_gc::DEFAULT_MIN_IDLE_SECS).is_reap() {
        return None;
    }
    let days = obs.idle_secs / 86_400;
    if !execute {
        println!("would reap {name} (idle {days}d; branch {branch} kept)");
        return Some(false);
    }
    let Some(bare) = find_bare_repo(wt_path) else {
        cprintln!("{YELLOW}skip {name} — no bare repo found{NC}");
        return Some(false);
    };
    let removed = crate::git::git_ok(&[
        "--git-dir",
        &bare.to_string_lossy(),
        "worktree",
        "remove",
        &wt,
    ]);
    if removed {
        cprintln!("{GREEN}reaped {name} (idle {days}d; branch {branch} kept){NC}");
        announce_reap(name, "idle");
    } else {
        cprintln!("{YELLOW}skip {name} — removal failed{NC}");
    }
    Some(removed)
}

/// Sweep one `.agent-*` pipeline scratch checkout (see [`bn_core::scratch_gc`]).
///
/// Returns `None` when the policy keeps it, `Some(removed)` when it is a reap candidate. Disposal
/// is a plain `git worktree remove` against the bare repo: a scratch worktree is detached, has no
/// note, no branch and no pool lease, so [`cleanup_one`]'s machinery has nothing to do here.
fn reap_scratch(
    wt_path: &Path,
    name: &str,
    cwds: &[(i32, std::path::PathBuf)],
    execute: bool,
) -> Option<bool> {
    let prefix = wt_path.join("");
    let occupied = cwds.iter().any(|(_, cwd)| cwd.starts_with(&prefix))
        || !tmux_windows_for(wt_path, "").is_empty();
    let obs = bn_core::scratch_gc::ScratchObservation {
        dir_name: name,
        dirty_files: dirty_count(&wt_path.to_string_lossy()),
        local_only_commits: local_only_commits(wt_path),
        occupied,
        age_secs: age_secs(wt_path),
    };
    let disposition =
        bn_core::scratch_gc::classify(&obs, &bn_core::scratch_gc::ScratchPolicy::default());
    if !disposition.is_reap() {
        // Occupied and grace are the normal states of a live sub-agent, so stay quiet about them.
        // Dirty and unpushed are not: that is a dead sub-agent's output with nowhere else to live,
        // and the only way anyone learns it exists is this line.
        if matches!(
            disposition,
            bn_core::scratch_gc::Disposition::Keep {
                reason: bn_core::scratch_gc::KeepReason::Dirty
                    | bn_core::scratch_gc::KeepReason::Unpushed
            }
        ) {
            cprintln!(
                "{YELLOW}hold {name} — leaked scratch worktree with {} work in it{NC}",
                disposition.reason_label()
            );
        }
        return None;
    }
    if !execute {
        println!("would reap {name} (leaked scratch)");
        return Some(false);
    }
    let Some(bare) = find_bare_repo(wt_path) else {
        cprintln!("{YELLOW}skip {name} — no bare repo found{NC}");
        return Some(false);
    };
    let removed = crate::git::git_ok(&[
        "--git-dir",
        &bare.to_string_lossy(),
        "worktree",
        "remove",
        "--force",
        &wt_path.to_string_lossy(),
    ]);
    if removed {
        cprintln!("{GREEN}reaped {name} (leaked scratch){NC}");
    } else {
        cprintln!("{YELLOW}skip {name} — removal failed{NC}");
    }
    Some(removed)
}

/// The branch checked out in `wt`, or `None` when it is detached (an idle pool slot,
/// `_release-main`). `git branch --show-current` prints nothing there rather than failing, and an
/// empty name sent to `gh pr view` resolves to some other PR — which is how a detached checkout
/// came to read as "merged".
fn checked_out_branch(wt: &str) -> Option<String> {
    git_out(&["-C", wt, "branch", "--show-current"]).filter(|b| !b.is_empty())
}

/// Why a worktree is reapable (with the `force` to pass cleanup), or `None` to keep it.
/// A merged PR uses force=false so a dirty post-merge worktree is spared.
pub fn reap_reason(wt_path: &Path) -> Option<(String, bool)> {
    let wt = wt_path.to_string_lossy();
    let branch = checked_out_branch(&wt)?;
    if bn_core::agent::is_reserved_branch(&branch) {
        return None;
    }
    // A shipped ship: PR merged (reuse the existing check). force=false so cleanup still refuses a
    // dirty worktree (don't discard uncommitted post-merge edits).
    if let Some(bare) = find_bare_repo(wt_path) {
        let remote = remote_for(&bare);
        if remote != Remote::Other && pr_state(&remote, &branch) == "MERGED" {
            return Some(("merged PR".into(), false));
        }
    }
    None
}

/// Commits on the worktree ahead of the repo's default branch (main, else master); 0 if undetermined.
pub fn commits_ahead(wt: &Path) -> u32 {
    for base in ["main", "master"] {
        if let Some(n) = git_out(&[
            "-C",
            &wt.to_string_lossy(),
            "rev-list",
            "--count",
            &format!("{base}..HEAD"),
        ]) {
            if let Ok(n) = n.parse::<u32>() {
                return n;
            }
        }
    }
    0
}

/// Clean a single worktree: verify the PR, close the note, remove the worktree + branch, and
/// kill its tmux window(s).
///
/// **The one reclaim path.** `prefix x` (via `workspan wt close --reclaim`), `prefix D`, `workspan wt
/// cleanup`, `workspan close`, `wt merge` and the reaper all arrive here, and the two shapes of worktree
/// fork exactly once: a `_pool/<n>` slot hands its *lease* back and keeps its checkout (warm-reset
/// for the next tenant), while a conventional worktree is removed outright behind the merged-PR /
/// clean-tree gates. Nothing else in the codebase may remove a worktree or drop a lease.
#[allow(
    clippy::result_unit_err,
    reason = "Err(()) means refused with the reason already printed; callers only branch on it"
)]
pub fn cleanup_one(
    cfg: &Config,
    wt_path: &Path,
    worktree_dir: &Path,
    force: bool,
) -> Result<(), ()> {
    if let Some(held) = workspace_hold(cfg, wt_path, force, true) {
        return held;
    }
    reclaim_one(cfg, wt_path, worktree_dir, force)
}

/// A workspace member is reclaimed with its workspace, never alone (see
/// [`crate::wt_pool::workspace`]): `Some` when the workspace decided — held while a sibling PR is
/// unfinished, or the whole workspace released once none is. `force` takes the member out of its
/// workspace and lets the caller reclaim it alone. `notify` raises the "waiting" notice; the
/// background sweeps pass false so a held member does not re-announce itself every run.
pub(crate) fn workspace_hold(
    cfg: &Config,
    wt_path: &Path,
    force: bool,
    notify: bool,
) -> Option<Result<(), ()>> {
    use crate::wt_pool::workspace::{self, Gate};
    if force {
        workspace::forget(wt_path);
        return None;
    }
    match workspace::gate(wt_path) {
        Gate::NotMember => None,
        Gate::Waiting { name, pending } => {
            let waiting = pending.join(", ");
            cprintln!("{YELLOW}workspace {name}: holding until {waiting} finish{NC}");
            if notify {
                let _ = bn_core::attention::add(
                    "wt-cleanup",
                    &format!("Workspace {name} waiting on {waiting}"),
                    "info",
                    None,
                    None,
                    None,
                    Some(&format!("workspace:{name}:waiting:{waiting}")),
                    &today(),
                );
            }
            Some(Ok(()))
        }
        Gate::Complete { name } => {
            let ws = workspace::load(&name)?;
            let out = workspace::release_all(cfg, ws, false);
            cprintln!("{GREEN}workspace {name}: {out}{NC}");
            Some(if out["done"] == true { Ok(()) } else { Err(()) })
        }
    }
}

/// [`cleanup_one`] without the workspace gate: what a workspace uses to release its own members.
pub(crate) fn reclaim_one(
    cfg: &Config,
    wt_path: &Path,
    worktree_dir: &Path,
    force: bool,
) -> Result<(), ()> {
    if let Some(slot) = crate::wt_pool::pool_slot_root(wt_path) {
        if let Some(own) = own_window_in(&slot, worktree_dir) {
            hand_off_own_slot(&slot, worktree_dir, &own, force);
            return Ok(());
        }
        let outcome = crate::wt_pool::release_slot(cfg, &slot, force);
        if let Some(msg) = outcome.message() {
            println!("{msg}");
        }
        // A slot that is already free needed no reclaiming — that is the goal state, not a failure.
        // The distinction matters because this runs in the background: collapsing "already free"
        // into "refused" would log a failed cleanup every time a slot came back by another route
        // first, and a log that cries wolf is one nobody reads.
        return match outcome {
            crate::wt_pool::SlotRelease::Returned { .. }
            | crate::wt_pool::SlotRelease::NotLeased { .. } => Ok(()),
            _ => Err(()),
        };
    }
    cleanup_one_with_policy(cfg, wt_path, worktree_dir, force, CleanupPolicy::Strict)
}

/// The tmux window we are running in, when we are running inside worker slot `slot`: cleanup was
/// asked for from the slot's own agent or shell, which is itself the occupant that makes
/// `release_slot` refuse. `None` outside tmux, outside the slot, and in the main slot.
fn own_window_in(slot: &Path, worktree_dir: &Path) -> Option<String> {
    std::env::var("TMUX_PANE").ok()?;
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let repo = slot
        .parent()?
        .parent()?
        .file_name()?
        .to_string_lossy()
        .to_string();
    if canon(slot) == canon(&crate::main_slot::path(worktree_dir, &repo))
        || !canon(&cwd()).starts_with(canon(slot))
    {
        return None;
    }
    crate::reap::current_window_id()
}

/// Leave slot `slot` and return it: the tmux server runs the return from a temp dir a moment
/// later, records the outcome on the attention list, and our own window (the agent in the slot) is
/// closed. The return has to outlive us — while our window is alive it is the occupant the return
/// would refuse.
fn hand_off_own_slot(slot: &Path, worktree_dir: &Path, own_window: &str, force: bool) {
    let repo = slot
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|r| r.to_string_lossy().to_string())
        .unwrap_or_default();
    let slot_s = slot.to_string_lossy().to_string();
    let branch = checked_out_branch(&slot_s).unwrap_or_default();
    let exe = shq(&std::env::current_exe()
        .unwrap_or_else(|_| PathBuf::from("workspan"))
        .to_string_lossy());
    let attn = |text: &str, severity: &str| {
        format!(
            "{exe} attn add {} --severity {severity} --source wt-cleanup --repo {} --branch {} \
             --key {}",
            shq(text),
            shq(&repo),
            shq(&branch),
            shq(&format!("wt-cleanup:{slot_s}:{branch}")),
        )
    };
    let label = format!("{repo}/{branch}");
    let job = format!(
        "sleep 2; if {exe} wt cleanup {}{}; then {}; else {}; fi >/dev/null 2>&1",
        shq(&slot_s),
        if force { " --force" } else { "" },
        attn(
            &format!("Cleaned up {label}: agent window closed, pool slot returned"),
            "info"
        ),
        attn(
            &format!("Cleanup of {label} closed its agent window but could not return {slot_s}"),
            "warn"
        ),
    );
    let tmp = std::env::temp_dir();
    // `run-shell` expands tmux formats (`#{..}`, `#(..)`) before the shell sees the command, and
    // a branch name may contain `#`: double it so the text reaches the shell literally.
    let job = job.replace('#', "##");
    let _ = tmux_run(&["run-shell", "-b", "-c", &tmp.to_string_lossy(), &job]);
    cprintln!("{GREEN}Closing this window and returning {slot_s}; the result lands on the attention list{NC}");
    kill_tmux_windows_into(
        &[own_window.to_string()],
        true,
        &respawn_fallback(worktree_dir, &repo),
    );
}

/// Automatic reap may discard clean commits made after a confirmed merged PR head, while keeping
/// every normal cleanup guard (dirty tree, open note work, and unmerged/rewritten divergence).
#[allow(
    clippy::result_unit_err,
    reason = "Err(()) means refused with the reason already printed; callers only branch on it"
)]
pub fn cleanup_one_for_reap(
    cfg: &Config,
    wt_path: &Path,
    worktree_dir: &Path,
    force: bool,
) -> Result<(), ()> {
    if let Some(held) = workspace_hold(cfg, wt_path, force, false) {
        return held;
    }
    cleanup_one_with_policy(
        cfg,
        wt_path,
        worktree_dir,
        force,
        CleanupPolicy::MergedDescendant,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CleanupPolicy {
    Strict,
    MergedDescendant,
}

fn cleanup_one_with_policy(
    cfg: &Config,
    wt_path: &Path,
    worktree_dir: &Path,
    force: bool,
    policy: CleanupPolicy,
) -> Result<(), ()> {
    let Some(bare) = find_bare_repo(wt_path) else {
        ceprintln!(
            "{RED}Could not find bare repo for: {}{NC}",
            wt_path.display()
        );
        return Err(());
    };
    // A detached worktree (`git branch --show-current` is empty) has no branch to map to a PR. This
    // happens when the branch was deleted out from under it — e.g. after a squash-merge + branch
    // delete, the worktree is left parked on a bare commit. Without this case it can never be
    // reclaimed: cleanup would query a PR for an empty branch and bail. Fall back to the directory
    // name as a label, and decide reclaimability by whether HEAD already landed in the default
    // branch instead of by PR state.
    let raw_branch = git_out(&["-C", &wt_path.to_string_lossy(), "branch", "--show-current"])
        .unwrap_or_default();
    let detached = raw_branch.is_empty();
    let dirname = wt_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let branch = if detached {
        dirname.clone()
    } else {
        raw_branch
    };
    if bn_core::agent::is_reserved_branch(&branch) {
        ceprintln!("{RED}Refusing to clean up '{branch}' worktree{NC}");
        return Err(());
    }

    let remote = remote_for(&bare);
    let label = remote.label();
    let bare_s = bare.to_string_lossy().to_string();
    let wt_s = wt_path.to_string_lossy().to_string();

    let reclaimable = if detached {
        // No PR to query. Reclaimable iff HEAD is contained in the default branch — i.e. the work
        // has merged. Check the remote-tracking default first (reflects a just-merged PR), then the
        // local one. If neither contains it the worktree may hold unmerged commits — require --force.
        let default = git_out(&["--git-dir", &bare_s, "symbolic-ref", "--short", "HEAD"])
            .unwrap_or_else(|| "main".to_string());
        let merged = run_git(&[
            "-C",
            &wt_s,
            "merge-base",
            "--is-ancestor",
            "HEAD",
            &format!("origin/{default}"),
        ]) || run_git(&["-C", &wt_s, "merge-base", "--is-ancestor", "HEAD", &default]);
        if merged {
            cprintln!("{GREEN}{label}/{dirname} — detached, HEAD already in {default}{NC}");
        } else {
            cprintln!(
                "{YELLOW}{label}/{dirname} — detached worktree, HEAD not in {default} \
                 (unmerged commits?){NC}"
            );
        }
        merged
    } else {
        match pr_state(&remote, &branch).as_str() {
            "MERGED" => {
                // `pr_state` matched a merged PR by branch NAME only. Before force-deleting the
                // branch, confirm the worktree contains a merged PR head. Normal cleanup requires
                // an exact match; automatic reap also accepts clean post-merge descendants so
                // agent-authored wrap-up commits cannot wedge an orchestrate slot.
                let local_head = git_out(&["-C", &wt_s, "rev-parse", "HEAD"]);
                let merged_heads = merged_pr_heads(&remote, &branch);
                if merged_tip_reclaimable(&wt_s, local_head.as_deref(), &merged_heads, policy) {
                    cprintln!("{GREEN}{label}/{branch} — PR merged{NC}");
                    true
                } else {
                    cprintln!(
                        "{YELLOW}{label}/{branch} — a merged PR matches this branch name, but the \
                         local tip isn't what shipped (branch reused, or commits past the merge); \
                         use --force to clean anyway{NC}"
                    );
                    false
                }
            }
            "NONE" | "" => {
                cprintln!("{YELLOW}{label}/{branch} — no PR found{NC}");
                false
            }
            other => {
                cprintln!("{YELLOW}{label}/{branch} — PR is {other}, not merged{NC}");
                false
            }
        }
    };
    if !reclaimable && !force {
        cprintln!("{YELLOW}Use --force to clean anyway{NC}");
        return Err(());
    }

    let repo = repo_name(&bare);
    let stuck_key = format!("wt-stuck:{repo}/{branch}");

    // Don't reclaim a worktree whose note still has open todos or blockers — unfinished tracked
    // work outlives the merge. --force overrides. (Resolve the note from the worktree path.)
    let ctx = resolver::resolve(cfg, wt_path).ok();
    if !force {
        if let Some(ctx) = &ctx {
            if let Some(status) = bn_core::rollups::status(cfg, ctx) {
                let open_todos = status.open_todos;
                let blockers = status.blockers;
                if open_todos > 0 || blockers > 0 {
                    cprintln!(
                        "{YELLOW}{label}/{branch} — {open_todos} open todo(s), {blockers} blocker(s); \
                         skipping (finish them, or --force){NC}"
                    );
                    return Err(());
                }
            }
        }
    }

    // Merged but dirty: `git worktree remove` would refuse. Don't thrash on it every poll — leave
    // it, say why once, and raise a keyed (idempotent) attention item so `workspan doctor` surfaces it
    // without re-notifying. The item is resolved below once the worktree is actually removed.
    if !force {
        let wt_str = wt_path.to_string_lossy();
        let files = dirty_files(&wt_str);
        let changes = files.len();
        if should_refuse_dirty(force, changes) {
            cprintln!(
                "{YELLOW}{label}/{branch} — merged but {changes} uncommitted; left in place \
                 (commit or stash, then it auto-clears){NC}"
            );
            let _ = bn_core::attention::add_new(
                &bn_core::attention::NewAttn {
                    source: "wt-cleanup",
                    title: &format!(
                        "merged worktree {repo}/{branch} has {changes} uncommitted change(s) — \
                         commit or stash to reclaim it"
                    ),
                    severity: "warn",
                    repo: Some(&repo),
                    branch: Some(&branch),
                    key: Some(&stuck_key),
                    worktree_path: Some(&wt_str),
                    uncommitted_files: files,
                    ..Default::default()
                },
                &today(),
            );
            return Err(());
        }
    }

    // Resolve symlinks on both sides: a worktree path built from a symlinked config dir won't
    // string-prefix the realpath `current_dir()` returns, which would skip the step-out below
    // and leave the process sitting in a deleted directory.
    let cwd_inside = {
        let here = cwd();
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        canon(&here).starts_with(canon(wt_path)) || here.starts_with(wt_path)
    };
    let sanitized = sanitize_branch(&branch);

    // Capture the worktree's tmux window(s) BEFORE removal — panes keep a stale cwd afterward.
    let wins = tmux_windows_for(wt_path, &sanitized);

    // Kill the worktree's agent process trees up front (#503): before `git worktree remove`, so the
    // removal isn't racing a live agent still writing to the tree, and so no straggler survives even
    // if removal later fails. `kill_window_trees` skips the current window (our own shell).
    crate::reap::kill_window_trees(&wins);

    let mut remove = vec!["--git-dir", &bare_s, "worktree", "remove"];
    // Git never removes a worktree with submodules unless forced, however clean it is. Forcing also
    // skips git's own dirty check and drops the submodules' git dirs, so re-probe and fail closed.
    let submodules = has_submodules(wt_path);
    if submodules && !force && !submodules_safe_to_force(&wt_s) {
        ceprintln!(
            "{RED}{label}/{branch} — submodules hold uncommitted, unpushed or stashed work \
             (or git could not say); left in place{NC}"
        );
        return Err(());
    }
    if force || submodules {
        remove.push("--force");
    }
    remove.push(&wt_s);
    if !run_git(&remove) {
        ceprintln!("{RED}Worktree removal failed (uncommitted changes? try --force){NC}");
        return Err(());
    }

    // If we were inside the worktree, our cwd is now a deleted dir — step out before more work.
    if cwd_inside {
        let _ = std::env::set_current_dir(worktree_dir)
            .or_else(|_| std::env::set_current_dir(home()))
            .or_else(|_| std::env::set_current_dir("/"));
    }

    // No branch to delete on a detached worktree (it was already gone — that's why we're here).
    let branch_deleted = delete_local_branch(&bare_s, &branch, detached);
    rmdir_if_empty_repo(wt_path, worktree_dir);
    ack_stuck(&stuck_key); // it's gone now — clear any prior merged-but-dirty attention item
    kill_tmux_windows(&wins, cwd_inside);
    if branch_deleted {
        cprintln!("{GREEN}Cleaned {branch}{NC}");
        Ok(())
    } else {
        ceprintln!("{RED}Worktree removed, but local branch deletion failed: {branch}{NC}");
        Err(())
    }
}

fn delete_local_branch(bare_s: &str, branch: &str, detached: bool) -> bool {
    detached || crate::git::git_ok(&["--git-dir", bare_s, "branch", "-D", branch])
}

/// Resolve any open attention item carrying `key` (the merged-but-dirty notice for a worktree),
/// now that the worktree has been cleaned. No-op if none is open.
pub fn ack_stuck(key: &str) {
    for item in bn_core::attention::open_items(&today()) {
        if item.key.as_deref() == Some(key) {
            let _ = bn_core::attention::ack(&item.id);
        }
    }
}

/// Sweep away stale merged-but-dirty notices (#534). The `wt-stuck:<repo>/<branch>` item raised
/// when a merged worktree is left dirty is otherwise only cleared by [`ack_stuck`] inside
/// `cleanup_one`'s own success path — so a worktree reaped any other way (`git worktree remove
/// --force`, a manual `rm`, or removal on another host) orphans the item forever. Decoupled from
/// that single code path, this independently acks every live `wt-stuck:*` whose worktree is gone
/// from `git worktree list`, or is still present but now clean (nothing left to commit/stash).
/// Both the started/in-flight and open lanes are swept, since an orphaned notice may sit in either.
///
/// Safe to run on every cleanup poll and from `workspan doctor`: a genuinely still-stuck worktree is
/// present *and* dirty, so it is never acked; re-acking an already-resolved item is a no-op. The
/// worktree-absent signal is primary — it's unambiguous — with the clean-tree signal catching the
/// case where the changes were committed/stashed out of band.
pub fn reconcile_stuck(cfg: &Config) {
    let is_stuck = |k: &Option<String>| k.as_deref().is_some_and(|k| k.starts_with("wt-stuck:"));
    let mut candidates: Vec<(String, String)> = Vec::new();
    for item in bn_core::attention::open_items(&today()) {
        if is_stuck(&item.key) {
            candidates.push((item.id, item.key.unwrap()));
        }
    }
    for s in bn_core::attention::started_items() {
        if is_stuck(&s.item.key) {
            candidates.push((s.item.id, s.item.key.unwrap()));
        }
    }
    if candidates.is_empty() {
        return;
    }

    // Map every live worktree to its stuck-key and dirty count. A key absent from this map means
    // the worktree is gone; present-with-zero means it was cleaned out of band.
    let (bare_dir, _) = layout(cfg);
    let mut live: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for bare in bare_repos(&bare_dir) {
        let repo = repo_name(&bare);
        for wt in list_worktree_paths(&bare_dir, Some(&bare)) {
            let branch = wt_branch_name(&wt);
            live.insert(format!("wt-stuck:{repo}/{branch}"), dirty_count(&wt));
        }
    }

    for (id, key) in candidates {
        let stale = match live.get(&key) {
            None => true,               // worktree gone — the notice can never self-clear
            Some(&dirty) => dirty == 0, // present but clean — nothing left to reclaim
        };
        if stale {
            let _ = bn_core::attention::ack(&id);
        }
    }
}

// --- reset (top-level `workspan reset`) ------------------------------------------

pub fn wt_branch_name(wt: &str) -> String {
    Path::new(wt)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn merged_tip_reclaimable(
    wt: &str,
    local_head: Option<&str>,
    merged_heads: &[String],
    policy: CleanupPolicy,
) -> bool {
    let Some(local_head) = local_head else {
        return false;
    };
    merged_heads.iter().any(|head| {
        head == local_head
            || (policy == CleanupPolicy::MergedDescendant
                && run_git(&["-C", wt, "merge-base", "--is-ancestor", head, local_head]))
    })
}

fn should_refuse_dirty(force: bool, changes: usize) -> bool {
    !force && changes > 0
}

fn has_submodules(wt_path: &Path) -> bool {
    wt_path.join(".gitmodules").exists()
}

/// True only when git confirms nothing would be lost by force-removing this worktree: a clean
/// tree, and no submodule with commits on no remote or a stash. Any failed probe answers false.
fn submodules_safe_to_force(wt: &str) -> bool {
    const UNSAVED: &str = "git log --branches HEAD --not --remotes --oneline && git stash list";
    dirty_count(wt) == 0
        && git_out(&[
            "-C",
            wt,
            "submodule",
            "foreach",
            "--quiet",
            "--recursive",
            UNSAVED,
        ])
        .is_some_and(|out| out.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forcing_a_submodule_worktree_fails_closed_when_git_cannot_answer() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitmodules"), "").unwrap();
        assert!(has_submodules(dir.path()));
        assert!(!submodules_safe_to_force(&dir.path().to_string_lossy()));
    }

    #[test]
    fn a_finished_legacy_scout_note_does_not_authorize_reaping() {
        let temp = tempfile::tempdir().unwrap();
        let wt = temp.path().join("repo/finished-investigation");
        std::fs::create_dir_all(&wt).unwrap();
        let out = std::process::Command::new("git")
            .args(["init", "-q", "--initial-branch=finished-investigation"])
            .current_dir(&wt)
            .output()
            .unwrap();
        assert!(out.status.success());
        let cfg = bn_core::test_support::config(&temp.path().join("notes"));
        let ctx = bn_core::resolver::Resolved {
            repo: "repo".into(),
            branch: "finished-investigation".into(),
        };
        let note_path = cfg.artifact_dir(&ctx).join("note.md");
        std::fs::create_dir_all(note_path.parent().unwrap()).unwrap();
        std::fs::write(&note_path, "## Decisions\n- task: scout\n\nagent done\n").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::open(&note_path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();

        assert_eq!(reap_reason(&wt), None);
        assert!(wt.is_dir());
        assert!(note_path.is_file());
    }
}
