//! Returns an agent scheduled for its own slot (`wt pool return --when-idle`).
//!
//! An agent cannot hand back the slot it is sitting in: it is the occupant a return refuses. So it
//! marks the lease instead, and the `pool-returns` job on the 5-minute tick finishes the return once
//! the agent has gone. Nothing else on a timer frees a slot, and the job never forces one.
use super::*;
use serde_json::{json, Value};

/// Mark the lease on `slot` for return. Never returns the slot on the spot, even when it looks
/// empty: a sandboxed caller has its own PID namespace and cannot see the agents in the slot.
pub fn schedule_return(slot: &Path) -> Result<Value, (&'static str, String)> {
    let Some((repo, n, pdir)) = slot_parts(slot) else {
        return Err(("invalid", format!("{} is not a pool slot", slot.display())));
    };
    let dirty = wt::dirty_count(&slot.to_string_lossy());
    if dirty > 0 {
        return Err((
            "not_returned",
            format!("pool slot {n} ({repo}) has {dirty} uncommitted change(s); commit them first"),
        ));
    }
    let _lock = lock_leases(&pdir);
    let mut leases = read_leases(&pdir);
    let Some(lease) = leases
        .owner_slot(n)
        .and_then(|owner| leases.slots.get_mut(&owner))
    else {
        return Ok(json!({ "outcome": "not_leased", "repo": repo, "slot": n }));
    };
    lease.return_when_idle = true;
    let branch = lease.branch.clone();
    write_leases(&pdir, &leases).map_err(|e| ("not_returned", e.to_string()))?;
    Ok(json!({ "outcome": "scheduled", "repo": repo, "slot": n, "branch": branch }))
}

/// `pool-returns`: finish every scheduled return whose slot is now empty and clean.
pub fn job_pool_returns(cfg: &Config, _ctx: Option<&bn_core::resolver::Resolved>) -> i32 {
    let (_, worktree_dir) = wt::layout(cfg);
    let mut failed = false;
    for repo in bn_core::pool::pooled_repos(cfg) {
        let pdir = pool_dir(&worktree_dir, &repo);
        let due: Vec<u32> = read_leases(&pdir)
            .slots
            .iter()
            .filter(|(_, lease)| lease.return_when_idle)
            .map(|(&n, _)| n)
            .collect();
        for n in due {
            let slot = slot_path(&pdir, n);
            let outcome = release_scheduled_slot(cfg, &slot);
            if matches!(outcome, SlotRelease::Returned { .. }) {
                workspace::forget(&slot);
            }
            failed |= matches!(outcome, SlotRelease::Failed { .. });
            if let Some(msg) = outcome.message() {
                bn_core::job_output::native_job_line(&format!("pool-returns: {msg}"), false);
            }
        }
    }
    i32::from(failed)
}
