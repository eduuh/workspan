---
name: dispatch-plan-review-gate
internal: true
description: Concrete plan-review gate protocol appended after a ship workflow
arguments:
  - { name: repo, description: Target repository., required: true }
  - { name: branch, description: Target branch., required: true }
  - { name: session_id, description: Dispatch session id., required: true }
  - { name: reviewers, description: Required independent reviewer count., required: true }
  - { name: quorum, description: Required approval quorum., required: true }
  - { name: plan_file, description: Markdown plan file to submit., required: true }
  - { name: verification_requirement, description: Optional post-approval verification clause., required: false }
---
=== PLAN-REVIEW GATE ===

Before implementing anything or opening a PR, register the plan and wait for approval. This gate
owns the plan lifecycle: the workflow's "no active plan → stop and recommend `plan`" case does
not apply here — you write the plan yourself, below.

1. Investigate, then write the plan as Markdown — approach, touched files, risks — directly into
   the Workspan-owned draft file `{{plan_file}}`, not a duplicate task checklist.
2. Submit that exact file, fan out the reviewers, and pause:
   `workspan review submit --repo {{repo}} --branch {{branch}} --session {{session_id}} --reviewers {{reviewers}} --quorum {{quorum}} --plan-file {{plan_file}} [--label ...] [--path ...]`
   (include every source label and planned touched path so sensitive-plan checks cannot be
   bypassed), then `workspan review agents <id>` to spawn the {{reviewers}} fresh, independent,
   read-only critics.
3. Wait once, in the background: `workspan review wait <id>`. It blocks while the review is
   `pending` (saying so on stderr when consensus is `human-required` or `no-consensus`: those
   need a human even in unattended mode) and exits 0 approved, 10 changes-requested,
   11 rejected. Do not write code or open a PR before it returns.
4. `approved` (exit 0): promote the approved draft to the active plan with
   `workspan plan promote {{session_id}}`, then implement it via the workflow's execution loop.
   {{verification_requirement}} When the work is green and committed, run
   `~/.config/bn/repo/config/workflow/bin/finish.sh agent '<one line>'`: it pushes, opens or finds
   the PR, and reports `workspan agent done --pr <url>`.
5. `changes-requested` (exit 10): read `workspan review show <id>`, revise, resubmit the same review, and wait again.
6. `rejected` (exit 11): stop without implementing and run
   `workspan agent done --report-only --summary 'plan rejected'`.

=== END PLAN-REVIEW GATE ===
