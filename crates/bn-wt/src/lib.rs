//! Worktree and pool mechanics for workspan: the bare+worktree layout (`wt`), the warm worktree
//! pool (`wt_pool`), agent leases and occupancy, reaping, and the git/gh/tmux process seams they
//! share. The `workspan` CLI layers its commands (gate, merge, review) on top.

// The `wt` commands wrap a whole message in one colour run; gate at the sink so NO_COLOR holds.
macro_rules! cprintln {
    ($($arg:tt)*) => {
        println!("{}", $crate::style::strip_unless_enabled(&format!($($arg)*)))
    };
}

macro_rules! ceprintln {
    ($($arg:tt)*) => {
        eprintln!("{}", $crate::style::strip_unless_enabled_err(&format!($($arg)*)))
    };
}

pub use bn_core::notify::toast;
pub use bn_core::style;

pub mod agent_lease;
pub mod branch_fork;
pub mod gh;
pub mod git;
pub mod main_slot;
pub mod origin_fetch;
pub mod out;
pub mod proc;
pub mod reap;
pub mod wt;
pub mod wt_pool;
pub mod wt_pool_refresh;

pub use out::{fail, fail_json, json_ok};
