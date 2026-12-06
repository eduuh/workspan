//! `idle-cleanup` — run worktree cleanup whenever the machine is idle, not just on the clock.
//!
//! Rides the `tick-5m` cluster. Each tick checks two signals and does nothing unless both say the
//! machine is free:
//!
//! - **tmux is quiet** — every attached client has gone `BN_IDLE_CLEANUP_TMUX_MINS` (default 10)
//!   without a keypress, or none is attached. Same signal as the ntfy escalation's "away".
//! - **load is low** — the 1-minute load average per core is under
//!   `BN_IDLE_CLEANUP_MAX_LOAD_PCT` percent (default 50). An unreadable load does not block.
//!
//! Nothing here is tuned to one machine: the load limit is a fraction of whatever core count the
//! host reports, and both signals read the same way on Linux, WSL (`/proc/loadavg`) and macOS
//! (`sysctl vm.loadavg`), via `bn_core::machine::read_loadavg1`.
//!
//! When both hold, and the last idle run is at least `BN_IDLE_CLEANUP_COOLDOWN_MINS` (default 15)
//! old, it runs `wt-cleanup` (merged-PR worktrees, leaked scratch checkouts) and then `wt-prune`
//! (lost registrations, stale pool leases nobody is in). Both keep their own safety gates: no dirty
//! tree, no live agent, no unmerged branch is touched. The fixed 30-minute `wt-cleanup` cron stays
//! as the baseline for a machine that is never idle.
use crate::*;

/// The thresholds the gate applies.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    pub tmux_idle_secs: i64,
    pub max_load_per_core: f64,
    pub cooldown_secs: i64,
}

impl Policy {
    fn from_env() -> Self {
        Self {
            tmux_idle_secs: env_i64("BN_IDLE_CLEANUP_TMUX_MINS", 10) * 60,
            max_load_per_core: env_i64("BN_IDLE_CLEANUP_MAX_LOAD_PCT", 50) as f64 / 100.0,
            cooldown_secs: env_i64("BN_IDLE_CLEANUP_COOLDOWN_MINS", 15) * 60,
        }
    }
}

/// `Ok(())` when cleanup should run now, else why not.
pub(crate) fn gate(
    client_activity: &str,
    now: i64,
    load1: Option<f64>,
    cores: usize,
    last_run: Option<i64>,
    p: &Policy,
) -> Result<(), String> {
    if let Some(last) = last_run {
        let since = now - last;
        if since < p.cooldown_secs {
            return Err(format!("ran {}m ago", since / 60));
        }
    }
    if !crate::cmd::escalate::away_for(client_activity, now, p.tmux_idle_secs) {
        return Err("tmux in use".into());
    }
    if let Some(l) = load1 {
        let per_core = l / cores.max(1) as f64;
        if per_core >= p.max_load_per_core {
            return Err(format!("load {l:.2} on {cores} cores"));
        }
    }
    Ok(())
}

fn stamp_path(cfg: &Config) -> std::path::PathBuf {
    cfg.state_dir().join("idle-cleanup.last")
}

/// The native `idle-cleanup` job.
pub(crate) fn job_idle_cleanup(cfg: &Config, ctx: Option<&Resolved>) -> i32 {
    let now = bn_core::util::now_epoch_secs();
    let stamp = stamp_path(cfg);
    let last_run = std::fs::read_to_string(&stamp)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok());
    let clients =
        crate::proc::tmux_raw(&["list-clients", "-F", "#{client_activity}"]).unwrap_or_default();
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let load1 = bn_core::machine::read_loadavg1();
    if let Err(why) = gate(&clients, now, load1, cores, last_run, &Policy::from_env()) {
        native_job_line(&format!("idle-cleanup: skipped — {why}"), false);
        return 0;
    }
    // Stamp before running so a slow pass is not started again by the next tick.
    if let Some(dir) = stamp.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&stamp, now.to_string());
    native_job_line("idle-cleanup: machine idle — cleaning up", false);
    let cleanup = job_wt_cleanup(cfg, ctx);
    let prune = crate::cmd::wt_action_jobs::job_wt_prune(cfg, None);
    cleanup.max(prune)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Policy = Policy {
        tmux_idle_secs: 600,
        max_load_per_core: 0.5,
        cooldown_secs: 900,
    };
    const NOW: i64 = 10_000;

    #[test]
    fn runs_when_tmux_quiet_and_load_low() {
        assert!(gate("9000\n", NOW, Some(1.0), 4, None, &P).is_ok());
    }

    #[test]
    fn runs_with_no_clients_attached() {
        assert!(gate("", NOW, Some(0.1), 4, None, &P).is_ok());
    }

    #[test]
    fn skips_while_any_client_is_active() {
        let r = gate("9000\n9800\n", NOW, Some(0.1), 4, None, &P);
        assert_eq!(r.unwrap_err(), "tmux in use");
    }

    #[test]
    fn skips_under_high_load() {
        assert!(gate("", NOW, Some(2.0), 4, None, &P).is_err());
    }

    #[test]
    fn load_limit_scales_with_the_hosts_core_count() {
        // The same absolute load is busy for a small box and idle for a big one.
        assert!(gate("", NOW, Some(4.0), 4, None, &P).is_err());
        assert!(gate("", NOW, Some(4.0), 16, None, &P).is_ok());
    }

    #[test]
    fn unreadable_load_does_not_block() {
        assert!(gate("", NOW, None, 4, None, &P).is_ok());
    }

    #[test]
    fn cooldown_holds_back_a_second_run() {
        assert!(gate("", NOW, Some(0.0), 4, Some(NOW - 300), &P).is_err());
        assert!(gate("", NOW, Some(0.0), 4, Some(NOW - 900), &P).is_ok());
    }
}
