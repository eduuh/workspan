//! tmux wrappers, re-exported from the standalone `tmux-kit` crate, plus the one helper that needs
//! workspan's clock.

pub use tmux_kit::*;

/// Whether a **human is watching this tmux window**, now or within the decay window — the presence
/// signal every destructive fleet action (reap, hard restart, stop-after-ship kill) must consult
/// before it takes a pane away. The boolean face of [`observe_presence`], which is what most callers
/// want; use `observe_presence` directly to log *why* a lane was spared.
pub fn window_attended(target: &str) -> bool {
    observe_presence(target, crate::util::now_epoch_secs()).is_attended()
}
