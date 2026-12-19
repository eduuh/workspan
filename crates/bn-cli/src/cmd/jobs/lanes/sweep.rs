use super::{native_job_line, stamp, Lane, Outcome};

pub(crate) fn worktree_sweep(lane: &Lane) -> Outcome {
    let scope = lane.get("BN_SWEEP_REPO", "all");
    let branch = format!("sweep/{}", stamp());
    let assignment = format!("Run the worktree sweep over {scope} following the worktree-sweep skill exactly.

Order is load-bearing and is the reason this lane may run unattended at all:

1. INVENTORY first, and judge only on what it returns. Every command in the skill's step 1 is
   read-only or a dry run.
2. RESCUE before anything reclaims. For every worktree or pool slot that is stale by the skill's
   evidence but still holds uncommitted or untracked files, commit them onto the branch already
   checked out there, with a wip( ) subject saying they were rescued by the sweep and are
   unreviewed. Untracked new files matter most: they exist on no branch and no remote, and the
   'git clean -df' inside every reclaim path is what destroys them. A commit on a branch outlives
   the worktree that made it because worktrees share one object store. Push where a remote exists.
   Report the commit SHA per branch so a human can reset or rebase it.
3. RECLAIM only through 'workspan wt reap' and 'workspan wt pool prune', whose gates refuse a dirty tree. Never
   pass --force or --include-dirty, never run 'git worktree remove --force', and never invoke
   'workspan wt cleanup' or 'workspan run fleet-reap' from this lane: the first deletes branches, the second
   kills sessions, and config/crons.toml bans both from running unattended.
4. KEEP everything the skill's protected set covers, and say why for each one. Kept is a result.

Then report: what was rescued (branch and SHA), what was reclaimed and the evidence that made it
safe, how many pool slots went back to warm, and what is left for a human to decide. If a leak
class keeps recurring, file it with 'workspan task add' instead of sweeping it by hand every other day.");
    let args = [
        "dispatch",
        "--repo",
        "workspan",
        "--skill",
        "worktree-sweep",
        "--branch",
        &branch,
        "--name",
        "worktree sweep",
        "--fresh",
        "--agent",
        "--",
        &assignment,
    ];
    if lane.dry_run() {
        native_job_line(
            &format!("DRYRUN: {} {}", lane.get("BN", "workspan"), args.join(" ")),
            false,
        );
        return Ok(());
    }
    (lane.execute)(&mut lane.bn(&args)).map_err(|_| "dispatch failed")?;
    native_job_line(
        &format!("worktree-sweep: dispatched on bn/{branch} (scope {scope})"),
        false,
    );
    Ok(())
}
