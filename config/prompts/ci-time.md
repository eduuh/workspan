---
name: ci-time
description: "Find where a repo's GitHub Actions time goes and propose the one fix worth the most. Use when CI is slow, PRs wait for a runner, or to check whether a CI change helped."
when: PRs feel slow, jobs sit in the queue, or someone asks why CI takes so long, what to speed up, or whether an earlier CI fix worked.
keywords: [ci, slow, queue, waiting, runner, bottleneck, github actions, workflow time, cache, nx, affected, speed up]
arguments:
  - { name: repo, description: "owner/name. Omit for the current checkout's repo.", required: false }
  - { name: days, description: "How many days back to read. Default 14.", required: false }
---
Measure first, propose one fix, and change nothing until the user agrees. Repo: `{{repo}}`, days:
`{{days}}` (empty means the default).

## 1. Measure

    workspan stats ci-time --days 14

Add `--repo <owner/name>` for another repo. If it prints `Incomplete`, use fewer days before you
quote a total.

## 2. Read it

- **Waiting or running?** A long wait with short jobs is a capacity or routing problem; long jobs
  are a work problem. Medians show the usual PR, totals show where the hours went. Quote both.
- **`nothing: no matching runner was working`** is usually an offline runner or labels no runner
  has. Find out whether it was one outage before calling it a pattern: one bad night can be half of
  a fortnight's waiting.
- **A few long jobs often hold most of the hours.** Open the longest with `gh run view <id> --log`
  and find what they have in common: a lockfile change, a shared file, one slow suite.

## 3. Test the cause

Ask what the long jobs did that they did not need to. The usual suspect is a cache or
affected-project rule that is too broad. Look at the real cache inputs, not at what the docs claim.
In an Nx repo:

    npx nx run-many -t <targets> --graph=<file outside the repo>.json

`taskPlans` in that file lists every task's inputs. `AllExternalDependencies` means any npm change
reruns the task, which is wrong for a .NET, Python or Rust project.

Replay past PRs against the proposed rule before you quote a saving. Look for a project that really
does embed the thing you are about to exclude.

## 4. Report

- The biggest cause, with its hours and its share of the total.
- One fix, the saving as an estimate, and what it could break.
- What you did not measure.

After a fix lands, run the same command over the days since and compare medians for the same
workflow. The first runs after a cache change are cold, so leave them out.
