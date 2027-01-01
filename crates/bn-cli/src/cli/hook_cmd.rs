use crate::*;

/// Agent hooks read their payload on stdin. Worktree hooks use the dispatch environment.
#[derive(Subcommand, Debug)]
pub(crate) enum HookCmd {
    /// Show the local health summary and live agents on session startup.
    SessionStart,
    /// Deny destructive git commands and unnamed tmux sessions (PreToolUse / preToolUse).
    GuardGit,
    /// Opt-in post-create hook: copy missing .env and .env.local from BN_MAIN_PATH into the
    /// new worktree. Run only in the worktree identified by BN_WORKTREE_PATH.
    PostCreate,
    /// After a `git commit` (PostToolUse), push the branch to its own upstream, detached. Never the
    /// default branch, never forced, never a commit with a non-noreply address. Off: BN_AUTOPUSH_OFF=1.
    Autopush {
        /// Internal: the detached half that runs the push in this worktree and logs the outcome.
        #[arg(long, hide = true)]
        push: Option<std::path::PathBuf>,
    },
    /// Retired, does nothing: the agent that did the work schedules its own cleanup with
    /// `wt pool return --when-idle`. Still accepted because installed settings call it.
    #[command(hide = true)]
    MergeCleanup,
    /// Claude Code's statusLine: `[model] repo:branch`, and inside tmux the model and context use
    /// on the pane (`@bn_model`, `@bn_ctx`).
    Statusline,
    /// SessionStart: say when this branch has no remote yet, so the agent opens its draft PR.
    DraftPrNudge,
    /// A hook this binary does not know yet: do nothing and exit 64. Not 2, which a PreToolUse
    /// hook reads as "block"; non-zero, so a shim can tell and fall back to its shell version.
    #[command(external_subcommand)]
    Unknown(#[allow(dead_code)] Vec<String>),
}
