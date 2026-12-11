//! The mechanical-or-judgment class of a next action: what the morning skill used to work out by
//! hand from a table of kinds and the wording of attn items.
use super::{Action, ActionKind};

impl Action {
    /// `mechanical` when the action is a chore an agent may do with approval (a stale PR to
    /// update, an attn item whose title is a pure chore); `judgment` for everything else, including
    /// any attn wording that is ambiguous. What the morning skill used to classify by hand.
    pub fn class(&self) -> &'static str {
        const CHORES: [&str; 5] = ["rebase", "reformat", "re-run", "rerun", "nudge"];
        const DECISIONS: [&str; 6] = ["decide", "choose", "review", "investigate", "?", " or "];
        let mechanical = match self.kind {
            ActionKind::Pr => true,
            ActionKind::Attn => {
                let t = format!("{} {}", self.title, self.detail).to_lowercase();
                CHORES
                    .iter()
                    .any(|w| t.starts_with(w) || t.contains(&format!(" {w}")))
                    && !DECISIONS.iter().any(|w| t.contains(w))
            }
            _ => false,
        };
        if mechanical {
            "mechanical"
        } else {
            "judgment"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::next::ActionKind;

    fn action(kind: ActionKind, title: &str) -> Action {
        Action {
            kind,
            title: title.into(),
            detail: String::new(),
            link: None,
            repo: None,
            branch: None,
            momentum: None,
            attn_id: None,
            est: None,
            priority: 1,
            age: 0,
            age_hours: None,
        }
    }

    #[test]
    fn stale_prs_and_chore_attn_items_are_mechanical() {
        assert_eq!(action(ActionKind::Pr, "update #4").class(), "mechanical");
        assert_eq!(
            action(ActionKind::Attn, "rebase eduuh/workspan#12").class(),
            "mechanical"
        );
        assert_eq!(
            action(ActionKind::Attn, "please re-run nightly").class(),
            "mechanical"
        );
    }

    #[test]
    fn decisions_ambiguity_and_every_other_kind_are_judgment() {
        assert_eq!(
            action(ActionKind::Attn, "decide whether to rebase #3").class(),
            "judgment"
        );
        assert_eq!(
            action(ActionKind::Attn, "rebase or close #3").class(),
            "judgment"
        );
        assert_eq!(
            action(ActionKind::Attn, "look at the flaky test").class(),
            "judgment"
        );
        for k in [
            ActionKind::Review,
            ActionKind::Cron,
            ActionKind::Goal,
            ActionKind::Blocked,
            ActionKind::Wip,
        ] {
            assert_eq!(action(k, "rebase x").class(), "judgment");
        }
    }
}
