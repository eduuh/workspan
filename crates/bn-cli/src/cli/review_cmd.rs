//! `workspan review` — the plan-review gate (#349).
//!
//! Split out of `cli.rs` under the never-grow file-size ratchet, like `critic_cmd.rs`.
use crate::*;

/// The plan-review gate actions (#349). `submit`/`status` are the dispatched agent's write/poll
/// side; `list`/`show`/`approve`/`request-changes`/`reject` are the human's review side (also
/// reachable from the dashboard).
#[derive(Subcommand, Debug)]
pub(crate) enum ReviewCmd {
    /// Register (or re-submit) a plan for review — the agent-facing write. Creates a pending
    /// plan-review for --repo/--branch, reusing the open one on a change-request re-submit, and
    /// prints its id. The plan comes from --plan "<text>", --plan-file <path>, or stdin (default).
    Submit {
        /// Repo the plan is for. Default: this worktree's repo.
        #[arg(long)]
        repo: Option<String>,
        /// Branch the plan is for (e.g. dispatch/349). Default: this worktree's branch.
        #[arg(long)]
        branch: Option<String>,
        /// The agent/harness session id, for the trail.
        #[arg(long)]
        session: Option<String>,
        /// Plan text inline. Omit to use --plan-file, else stdin.
        #[arg(long)]
        plan: Option<String>,
        /// Read the plan (markdown) from a file. `-` reads stdin.
        #[arg(long)]
        plan_file: Option<String>,
        /// Number of independent agent reviewers. Omit for the original human-only gate.
        #[arg(long, default_value_t = 0)]
        reviewers: usize,
        /// Approval threshold; defaults to a strict majority of --reviewers.
        #[arg(long)]
        quorum: Option<usize>,
        /// Issue/plan label used by the high-risk heuristic. Repeat for multiple labels.
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Planned touched path or glob used by the high-risk heuristic. Repeat as needed.
        #[arg(long = "path")]
        paths: Vec<String>,
    },
    /// Print a plan-review's current status (pending | approved | changes-requested | rejected) —
    /// the agent's poll read while paused. `--json` prints the full record (status + notes).
    Status { id: String },
    /// Block until a plan-review leaves `pending`, print its status, and exit by verdict:
    /// 0 approved, 10 changes-requested, 11 rejected, 124 timed out, 1 unknown id. A pending
    /// review that needs a human (human-required, no-consensus) is said once on stderr and waited on.
    Wait {
        id: String,
        /// Give up after this many seconds (default: wait indefinitely).
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// List plan-reviews, newest first (pending ones need you). Bare `workspan review` runs this.
    List,
    /// Show one plan-review in full: the plan text, status, and any reviewer notes.
    Show {
        id: String,
        /// Reviewer-scoped view: includes the plan and policy but never peer ballots.
        #[arg(long)]
        reviewer: Option<String>,
    },
    /// Launch fresh headless reviewer agents for every unfilled ballot, then attach their
    /// structured verdicts to the review. `--add`/`--kind` scale the panel up on demand.
    Agents {
        id: String,
        /// Headless agent harness (copilot | claude).
        #[arg(long, default_value = "copilot")]
        harness: String,
        /// Optional harness model override.
        #[arg(long)]
        model: Option<String>,
        /// Grow the panel by N more reviewers before fanning out — on-demand scale-up for a
        /// deadlocked review. Defaults to the number of --kind values when only --kind is given.
        #[arg(long)]
        add: Option<usize>,
        /// Specialty for a scaled-up reviewer: rubber-duck | code-review. Repeat for several;
        /// pairs with --add to request typed critics (defaults to rubber-duck).
        #[arg(long = "kind")]
        kind: Vec<String>,
    },
    /// Record one independent agent verdict. Exactly one of --approve/--reject is required.
    Vote {
        id: String,
        /// Stable fresh reviewer/session identity.
        #[arg(long)]
        reviewer: String,
        #[arg(long)]
        approve: bool,
        #[arg(long)]
        reject: bool,
        /// Reviewer confidence percentage (0-100).
        #[arg(long)]
        confidence: Option<u8>,
        /// Optional rationale/findings for the human audit trail.
        #[arg(long)]
        notes: Option<String>,
        /// Concrete risk found by the reviewer. Repeat for multiple risks.
        #[arg(long = "risk")]
        risks: Vec<String>,
    },
    /// Open a plan in $EDITOR (nvim), save the edits back to the review, then approve / request
    /// changes. With no id, edits the newest open (pending/changes-requested) review. Bound to
    /// `prefix E` in tmux — a pending plan opens in an nvim popup. `--approve` /
    /// `--request-changes <notes>` skip the interactive prompt.
    Edit {
        /// Which review to edit; omit for the newest open (pending/changes-requested) one.
        id: Option<String>,
        /// After editing, approve immediately (skip the prompt).
        #[arg(long)]
        approve: bool,
        /// After editing, request changes with these notes (skip the prompt).
        #[arg(long = "request-changes")]
        request_changes: Option<String>,
    },
    /// Approve a pending plan-review — the agent may now implement + open the PR.
    Approve { id: String },
    /// Request changes on a pending plan-review — the agent revises the plan and re-submits.
    #[command(name = "request-changes")]
    RequestChanges {
        id: String,
        /// What to change — sent back to the agent (required).
        #[arg(long)]
        notes: String,
    },
    /// Reject a pending plan-review — the agent stops and ships nothing.
    Reject { id: String },
}
