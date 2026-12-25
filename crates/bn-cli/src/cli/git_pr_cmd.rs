use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum CmdGitPr {
    /// Link/open the PR for the current branch. `workspan pr <url>` records it; bare `workspan pr`
    /// resolves the stored PR (or `gh pr view`) and opens it (--copy / --show to copy/print).
    Pr {
        /// PR URL to record. Omit to read/open the stored (or gh-discovered) PR.
        url: Option<String>,
        /// Copy the URL to the clipboard instead of opening it.
        #[arg(long, short = 'c')]
        copy: bool,
        /// Print the URL instead of opening it.
        #[arg(long, short = 's')]
        show: bool,
    },
    /// Link the work item for the current branch. `workspan link <id>` records it; bare
    /// `workspan link` prints the stored work-item id.
    #[command(visible_alias = "wi")]
    Link {
        /// Work-item id to record. Omit to read the stored work item.
        id: Option<String>,
    },

    /// Append a timestamped progress entry to the governing task's context.
    LogProgress {
        #[arg(required = true)]
        text: Vec<String>,
    },

    /// Git diff stat vs the branch's base, its task state and open questions, and the commit-count
    /// ahead. A quick "where am I" — for this branch, or for any other worktree via `--path` /
    /// `--repo`+`--branch`, which is what makes it usable as a picker preview.
    #[command(visible_alias = "d")]
    Diff {
        /// Describe a different worktree: any directory inside it.
        #[arg(long, value_name = "DIR", conflicts_with_all = ["repo", "branch"])]
        path: Option<std::path::PathBuf>,
        /// Describe another repo's branch by name (with `--branch`). Resolved through the task
        /// rollup, so a pooled slot reports its real checkout.
        #[arg(long, requires = "branch")]
        repo: Option<String>,
        /// The branch to describe (with `--repo`).
        #[arg(long, requires = "repo")]
        branch: Option<String>,
        /// Base ref to diff against. Default: `origin/HEAD`, else the branch's upstream, else the
        /// first of origin/main, main, origin/master, master that resolves.
        #[arg(long)]
        base: Option<String>,
        /// Use `<base>...HEAD` — changes on this branch since it diverged — instead of the
        /// historical `<base>..HEAD`, which reports the base's own newer commits as yours.
        #[arg(long)]
        three_dot: bool,
    },
    /// Open a URL (or file) in the system browser, cross-platform (WSL → Windows). Prints the
    /// URL as a fallback when no opener works, so it's safe as a `$BROWSER` command. Replaces the
    /// `workflow/bin/wf-open` helper.
    Open { url: String },
    /// `workspan pr draft [title]`: give this branch a draft PR now — an empty start commit if it
    /// has none, a push with upstream, `gh pr create --draft` — and record it. GitHub only.
    /// `workspan pr packet <number> [github|ado]`: what a reviewer starts from — title, base,
    /// body, and the three-dot diff stat of this checkout against the base. Read-only.
    PrPacket {
        /// The PR number.
        number: String,
        /// github or ado. Default: the origin URL's host.
        host: Option<String>,
    },
    /// `workspan stats ci-time`: where a repo's GitHub Actions time goes — waits, run time, what
    /// held the runners, and the slowest steps. Read-only.
    CiTime {
        /// How many days back to read.
        #[arg(long, default_value_t = 14)]
        days: u32,
        /// `owner/name`. Default: this checkout's repo.
        #[arg(long)]
        repo: Option<String>,
    },
    PrDraft {
        /// PR title (a conventional-commit line). Default: the branch name.
        title: Option<String>,
    },
}
