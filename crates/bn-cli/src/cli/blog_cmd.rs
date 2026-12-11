//! `workspan blog` — the blog as the documentation of your repos.
//!
//! A post lists the repos it documents in its frontmatter (`repos: {workspan: <sha>}`), so the
//! blog stays the source of truth and a repo keeps only a minimal README with a generated block
//! of links to those posts.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum BlogCmd {
    /// Posts that document a repo, drafts included, with the commit each was last checked
    /// against. The default.
    List {
        /// Only posts documenting this repo.
        #[arg(long, value_name = "NAME")]
        repo: Option<String>,
    },
    /// What has drifted: posts, drafts included, whose repo has user-facing commits (feat,
    /// breaking, or not conventional; merges skipped) since the recorded commit, and READMEs whose generated block no longer
    /// matches the posts.
    Stale {
        /// Only this repo.
        #[arg(long, value_name = "NAME")]
        repo: Option<String>,
    },
    /// After refreshing a post, record each repo's current default-branch commit in it. Run
    /// inside a worktree of the blog repo.
    Mark {
        /// The post's slug.
        slug: String,
        /// Repos to stamp (repeatable). Default: every repo the post already lists. Naming a
        /// new one links the post to it.
        #[arg(long, value_name = "NAME")]
        repo: Vec<String>,
        /// Stamp the commit each repo was at on this date (`YYYY-MM-DD`) instead of its tip:
        /// for linking a post written earlier, so the drift since then shows as stale.
        #[arg(long, value_name = "DATE")]
        as_of: Option<String>,
    },
    /// Write the block of links to this repo's posts into the README of the worktree you are in,
    /// adding a `## Docs` section when it has none.
    Readme {
        /// Change nothing; exit 1 when the block is out of date.
        #[arg(long)]
        check: bool,
    },
}
