//! `workspan learnings promote|dismiss` — split out of `cli.rs` under the file-size ratchet.
use crate::*;

#[derive(Subcommand, Debug)]
pub(crate) enum LearningsCmd {
    /// Promote a learning to durable — mark it worth keeping (the human-in-the-loop "keep"). The
    /// query is a learning key from the view (e.g. `l3f9a12bc`) or a unique case-insensitive text
    /// substring; an ambiguous substring lists the candidates so you can rerun with a key.
    Promote {
        /// Learning key (from the view) or a unique text substring.
        query: Vec<String>,
        /// Optional rationale recorded alongside the decision.
        #[arg(long)]
        note: Option<String>,
    },
    /// Dismiss a one-off learning so it stops surfacing as unreviewed (the human-in-the-loop
    /// "drop"). Same key-or-substring resolution as `promote`.
    Dismiss {
        /// Learning key (from the view) or a unique text substring.
        query: Vec<String>,
        /// Optional rationale recorded alongside the decision.
        #[arg(long)]
        note: Option<String>,
    },
}
