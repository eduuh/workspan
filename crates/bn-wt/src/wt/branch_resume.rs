//! How a recreated worktree window finds the agent session to resume. The lookup reads workspan's
//! session registry, which lives above this crate, so the CLI registers it at startup.

use bn_core::resolver::Config;
use std::path::Path;
use std::sync::OnceLock;

/// A resumable agent session for a worktree.
pub struct WorktreeResume {
    pub harness: String,
    pub session_id: String,
    /// The `workspan agent launch …` line for the window's pane.
    pub command: String,
}

/// Finds the session to resume for `(worktree, branch)`, or `None`.
pub type ResumeLookup = fn(&Config, &Path, &str) -> Option<WorktreeResume>;

static RESUME_LOOKUP: OnceLock<ResumeLookup> = OnceLock::new();

/// Register the session lookup. Called once by the CLI at startup; later calls are ignored.
pub fn set_resume_lookup(lookup: ResumeLookup) {
    let _ = RESUME_LOOKUP.set(lookup);
}

/// The registered lookup's answer, or `None` when nothing is registered (tests, other binaries).
pub fn worktree_resume(cfg: &Config, worktree: &Path, branch: &str) -> Option<WorktreeResume> {
    RESUME_LOOKUP
        .get()
        .and_then(|lookup| lookup(cfg, worktree, branch))
}
