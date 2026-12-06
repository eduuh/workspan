//! `workspan repos` — the repo fleet as one addressable thing.
//!
//! Every other workspan command is scoped to the repo you are standing in, and the note layer is
//! already global (`workspan list` spans every repo). What was missing is the *git* side: a way to ask
//! all twelve clones a question at once. `workspan repos list` is the inventory; `workspan repos foreach` is
//! the fan-out, and its `--json` array (one row per repo, each with its own exit code) is the
//! scripting surface — a shell loop over `workspan repos list` cannot report per-repo failure without
//! reinventing it.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum ReposCmd {
    /// The inventory: every bare clone under the worktree layout's bare root, with its default
    /// branch, branch/worktree counts and last-commit age. The default when no subcommand is given.
    List,
    /// Every branch worktree across the fleet that needs you: uncommitted changes, commits not
    /// pushed (or no upstream at all), and how far it trails the repo's default branch. Local
    /// only — no fetch, no PR lookup — so "behind" is against the last fetched remote ref.
    Status {
        /// Also list worktrees with nothing to do (clean and pushed).
        #[arg(long)]
        all: bool,
        /// Restrict to these repos by name (repeatable). Default: every cloned repo.
        #[arg(long, value_name = "NAME")]
        repo: Vec<String>,
    },
    /// Search code across the fleet: `git grep` in every repo's default-branch worktree, in
    /// parallel, one `repo/path:line: text` row per match. `--pick` opens the matches in fzf with
    /// a preview and sends the chosen one to `$EDITOR +line`.
    Grep {
        /// A `git grep` basic regex.
        pattern: String,
        /// Match case-insensitively.
        #[arg(short = 'i', long)]
        ignore_case: bool,
        /// Restrict to these repos by name (repeatable). Default: every cloned repo.
        #[arg(long, value_name = "NAME")]
        repo: Vec<String>,
        /// Choose a match in fzf and open it in `$EDITOR`.
        #[arg(long)]
        pick: bool,
    },
    /// Run a command once per repo, in parallel, and report every repo's exit code.
    ///
    /// Runs in each repo's default-branch worktree (`<worktree_dir>/<repo>/main`), which every
    /// managed clone keeps; `--worktree` picks a different branch and `--bare` the git dir.
    ///
    /// Nothing is interpreted: the words after `foreach` are the argv, run directly (no shell).
    /// Pipe through `sh -c '…'` yourself when you want shell syntax.
    ///
    /// Note that `--json` is a global flag: it must come before `foreach`
    /// (`workspan --json repos foreach git status`), since everything after `foreach` is the argv.
    #[command(trailing_var_arg = true, allow_hyphen_values = true)]
    Foreach {
        /// Run in the worktree checked out on this branch instead of the default-branch one; a
        /// repo with no such worktree is skipped (reported as skipped, never as a failure).
        #[arg(long, value_name = "BRANCH", conflicts_with = "bare")]
        worktree: Option<String>,
        /// Run in the bare git dir instead of a worktree. Plumbing (`fetch`, `log`,
        /// `for-each-ref`) works there; anything needing a work tree does not.
        #[arg(long)]
        bare: bool,
        /// Restrict to these repos by name (repeatable). Default: every cloned repo.
        #[arg(long, value_name = "NAME")]
        repo: Vec<String>,
        /// How many repos to run at once (default 6).
        #[arg(long, default_value_t = 6, value_name = "N")]
        jobs: usize,
        /// The command and its arguments.
        #[arg(required = true)]
        argv: Vec<String>,
    },
}
