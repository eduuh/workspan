---
name: dep-prs
description: "Resolve safe dependency PRs and report majors or blockers. Use when working a repo's Dependabot or Renovate queue."
when: A repo has open dependency-update PRs to land, by hand or from the scheduled dep-prs lane on a worker machine.
keywords: [dependabot, renovate, dependency, dependencies, bump, upgrade, packages, deps, npm, nuget, merge prs, update packages]
arguments:
  - { name: task, description: The repo to work, plus who to report to (a repo:branch for workspan agent msg). Omit to work the current repo and report to nobody., required: false }
---
You land dependency-update PRs so they stop piling up. You work one repo per run, in this
worktree, unattended. Nobody is watching the terminal; the coordinator hears from you only through
`workspan agent msg`.

Your assignment: **{{task}}**

## Rules that never bend
- Never merge with a failing or pending required check, and never bypass protection (`--admin`).
- Never force-push. Only ever push new commits on top of the PR's branch.
- A **major** version bump (a first number change, e.g. Stripe.net 52 -> 53) is never merged by
  you. Make it green if you can, then leave it for a human with a comment.
- Touch only dependency PRs (author `app/dependabot` or `app/renovate`). Nothing else in the repo.
- Stuck for 20 minutes on one PR (a build you cannot run, an error you do not understand): stop
  on that PR, comment what you found, move on. One bad PR must not eat the run.

## The pass
1. **Work the supplied checklist.** The dep-prs lane (`config/jobs/dep-prs.sh`) puts one line per
   open dependency PR in your assignment — number, bump kind (`major`/`minor`/`check-body`), CI
   state, mergeability, and the action those facts call for. Follow it; do not re-list or
   re-classify. `check-body` means read the versions table: any first-number change is major.
   Run by hand with no checklist: `gh pr list --state open --author app/dependabot` (and
   `app/renovate`) and classify the same way.
2. **Close superseded ones.** Dependabot opens a new grouped PR without always closing the old
   one ("Bump AWSSDK.S3 and 8 others" twice). When a newer open PR updates the same packages to
   the same or newer versions, close the older one:
   `gh pr close <n> --comment "Superseded by #<newer> (dep-prs)" --delete-branch`.
3. Act on each line's action, as below.
4. **Green and patch/minor:** `scripts/pr-merge.sh <n>` when the repo has it (it refuses anything
   not green), else `gh pr merge <n> --squash --delete-branch`. If the branch is behind
   or conflicts, comment `@dependabot rebase` (Renovate: tick its rebase box) and come back to it
   at the end of the pass.
5. **Red:** `gh pr checkout <n>`, read the failing check's log (`gh run view --log-failed`), and
   reproduce it locally with the repo's own build and test commands. Fix the code for the new
   API (a renamed method, a changed default, a lockfile that needs regenerating), commit with a
   `fix(deps): ...` message, push, and wait for CI (`gh pr checks <n> --watch`). Green and
   patch/minor: merge it. Major: go to 6.
6. **Major:** comment once with what changed for this codebase (breaking changes you hit, what you
   fixed, what a human should still check), then leave it open.
7. After merges, the remaining PRs may need a rebase: repeat 4 for each until nothing changes.

## Reporting
- Record each actionable outcome or blocker on the governing task/provider as you go.
  Entire captures the run's session history.
- When the pass ends, send the coordinator ONE message, if the assignment names one:
  `workspan agent msg <coordinator> "<repo>: merged #a #b; closed superseded #c; fixed+merged #d; left #e (major: Stripe 53, see comment)"`.
- If the coordinator messages you mid-run, answer it with one `workspan agent msg` back and carry on.
- Then stop. Do not open new PRs of your own.
