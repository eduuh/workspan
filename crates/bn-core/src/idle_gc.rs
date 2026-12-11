//! Idle branch-worktree policy — the pure decision behind `workspan wt reap`'s sweep of worktrees
//! nobody has touched in two weeks.
//!
//! `wt reap` otherwise needs proof the work is *done* (a merged PR). A branch that was started and
//! then abandoned never produces that proof, so its checkout sits on disk forever. This rule
//! reclaims the **checkout** only: the branch is kept (locally and on its remote), so removing the
//! worktree loses nothing — `wt add <branch>` brings it back.
//!
//! Pure like [`crate::scratch_gc`]: the CLI captures the signals (git status, unpushed commits, the
//! process table, tmux panes, the last-activity time) and this module only classifies.

use serde::Serialize;

/// Two consecutive weeks without activity before a worktree is reclaimed.
pub const DEFAULT_MIN_IDLE_SECS: i64 = 14 * 24 * 60 * 60;

/// Why an idle worktree is spared. Serialized kebab-case for dry-run / JSON surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeepReason {
    /// A process is working in it, or a tmux window sits there.
    Occupied,
    /// Uncommitted or untracked files — removing the checkout would discard them.
    Dirty,
    /// A commit that exists on no remote — the checkout is its only copy.
    Unpushed,
    /// Touched within the idle window (or the last-activity time couldn't be read).
    Recent,
}

impl KeepReason {
    /// The kebab-case label used in dry-run / JSON / event surfaces.
    pub fn label(self) -> &'static str {
        match self {
            KeepReason::Occupied => "occupied",
            KeepReason::Dirty => "dirty",
            KeepReason::Unpushed => "unpushed",
            KeepReason::Recent => "recent",
        }
    }
}

/// The verdict for one worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum Disposition {
    /// Leave it alone.
    Keep { reason: KeepReason },
    /// Idle, empty of local-only work, nobody in it — remove the checkout, keep the branch.
    Reap,
}

impl Disposition {
    /// Whether this verdict reaps.
    pub fn is_reap(self) -> bool {
        matches!(self, Disposition::Reap)
    }
}

/// The observed state of one branch worktree.
#[derive(Debug, Clone, Copy)]
pub struct IdleObservation {
    /// A live process has its cwd inside, or a tmux window is open there.
    pub occupied: bool,
    /// Count of uncommitted + untracked entries.
    pub dirty_files: usize,
    /// Commits reachable from HEAD that exist on no remote.
    pub local_only_commits: usize,
    /// Seconds since the worktree's most recent activity (newest of its last commit, HEAD reflog,
    /// index and directory). `0` when unknown, which reads as fresh and so protects it.
    pub idle_secs: i64,
}

/// Classify one worktree → keep or reap. **Pure and total.** Every guard protects work, so none is
/// overridable: occupied, then dirty, then unpushed, then the idle window.
pub fn classify(obs: &IdleObservation, min_idle_secs: i64) -> Disposition {
    let reason = if obs.occupied {
        KeepReason::Occupied
    } else if obs.dirty_files > 0 {
        KeepReason::Dirty
    } else if obs.local_only_commits > 0 {
        KeepReason::Unpushed
    } else if obs.idle_secs < min_idle_secs {
        KeepReason::Recent
    } else {
        return Disposition::Reap;
    };
    Disposition::Keep { reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abandoned() -> IdleObservation {
        IdleObservation {
            occupied: false,
            dirty_files: 0,
            local_only_commits: 0,
            idle_secs: DEFAULT_MIN_IDLE_SECS,
        }
    }

    fn kept(obs: IdleObservation) -> Option<KeepReason> {
        match classify(&obs, DEFAULT_MIN_IDLE_SECS) {
            Disposition::Keep { reason } => Some(reason),
            Disposition::Reap => None,
        }
    }

    #[test]
    fn reaps_a_clean_pushed_worktree_idle_for_two_weeks() {
        assert_eq!(kept(abandoned()), None);
    }

    #[test]
    fn spares_one_touched_inside_two_weeks() {
        let obs = IdleObservation {
            idle_secs: DEFAULT_MIN_IDLE_SECS - 1,
            ..abandoned()
        };
        assert_eq!(kept(obs), Some(KeepReason::Recent));
    }

    #[test]
    fn unknown_activity_reads_as_fresh() {
        let obs = IdleObservation {
            idle_secs: 0,
            ..abandoned()
        };
        assert_eq!(kept(obs), Some(KeepReason::Recent));
    }

    #[test]
    fn never_discards_work_however_long_idle() {
        let old = IdleObservation {
            idle_secs: i64::MAX,
            ..abandoned()
        };
        let dirty = IdleObservation {
            dirty_files: 1,
            ..old
        };
        assert_eq!(kept(dirty), Some(KeepReason::Dirty));
        let unpushed = IdleObservation {
            local_only_commits: 1,
            ..old
        };
        assert_eq!(kept(unpushed), Some(KeepReason::Unpushed));
        let occupied = IdleObservation {
            occupied: true,
            ..old
        };
        assert_eq!(kept(occupied), Some(KeepReason::Occupied));
    }
}
