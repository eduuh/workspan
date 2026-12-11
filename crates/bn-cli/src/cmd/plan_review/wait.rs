//! `workspan review wait <id>` — block until a plan-review leaves `pending`, then exit by verdict, so
//! a paused agent waits once instead of hand-rolling a poll loop around `review status`.
use bn_core::plan_review::{self, ConsensusStatus, ReviewStatus};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(5);

/// The exit code for a decided status; `None` while it is still pending.
pub(super) fn verdict_code(status: ReviewStatus) -> Option<i32> {
    match status {
        ReviewStatus::Pending => None,
        ReviewStatus::Approved => Some(0),
        ReviewStatus::ChangesRequested => Some(10),
        ReviewStatus::Rejected => Some(11),
    }
}

pub(crate) fn emit_review_wait(id: &str, timeout: Option<u64>, as_json: bool) -> ! {
    let deadline = timeout.map(|s| Instant::now() + Duration::from_secs(s));
    let mut told_human = false;
    loop {
        let Some(review) = plan_review::get(id) else {
            super::emit_review_status(id, as_json);
            std::process::exit(1);
        };
        if let Some(code) = verdict_code(review.status) {
            super::emit_review_status(id, as_json);
            std::process::exit(code);
        }
        if !told_human
            && matches!(
                review.consensus,
                ConsensusStatus::HumanRequired | ConsensusStatus::NoConsensus
            )
        {
            eprintln!(
                "review {id}: consensus {} — waiting on a human decision",
                review.consensus.label()
            );
            told_human = true;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            eprintln!("review {id}: still pending after {}s", timeout.unwrap_or(0));
            std::process::exit(124);
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_decided_status_has_its_own_exit_code() {
        assert_eq!(verdict_code(ReviewStatus::Pending), None);
        assert_eq!(verdict_code(ReviewStatus::Approved), Some(0));
        assert_eq!(verdict_code(ReviewStatus::ChangesRequested), Some(10));
        assert_eq!(verdict_code(ReviewStatus::Rejected), Some(11));
    }
}
