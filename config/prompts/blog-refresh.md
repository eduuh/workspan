---
name: blog-refresh
description: "Bring blog posts that document a repo back in line with its code, then re-stamp them and the repo's README links. Use when `workspan blog stale` or a blog-stale attention item lists drifted posts."
when: A post with `repos:` frontmatter has user-facing commits in its repo since the recorded commit, or a README's blog block is out of date.
keywords: [blog stale, refresh post, update blog, docs drift, blog docs, readme links, outdated post]
arguments:
  - { name: task, description: The repo or post to refresh., required: false }
---
The blog is the documentation of the user's open-source repos: each repo keeps a minimal README
(what it is, install, a quickstart) plus a generated block of links to the posts. A post that
drifts from the code is a docs bug.

Your assignment: **{{task}}**

## Steps
1. `workspan blog stale --repo <repo>` lists each drifted post with the commits since it was
   checked. Read those commits (`git -C <repo> show <sha>`), not just their subjects.
2. In a worktree of the blog repo on a new branch (`post/refresh-<repo>`; a dispatched agent keeps
   the branch it was given), edit only what the commits made wrong: commands, flags, config keys,
   output, behaviour. Keep the post's argument and voice (load `write-like-me`). Bump `updatedAt`.
   If the repo changed so much that the post tells a different story, say so to the user instead
   of rewriting it.
3. Run every command the post shows against the current build where you can.
4. `workspan blog mark <slug>` re-stamps each refreshed post at the repo's current commit. If
   `workspan blog list` shows the post as `whole repo`, scope it in the same step: name the
   files and directories whose changes would make the post wrong
   (`workspan blog mark <slug> --repo <repo> --path <path> --path <path>`). A repo-wide post goes
   stale on every commit and buries the posts that really drifted.
5. Commit (no `Co-Authored-By` lines in the blog repo), push, and open a PR to `main`. Never merge it:
   merging deploys the site.
6. If the README block is stale, `workspan blog readme` in a worktree of that repo, and open a PR
   there. Keep the README minimal; move anything longer than a quickstart into a post.

## Judgment
- A post that only mentions a repo in passing does not document it. Do not add `repos:` to it.
- A draft (`published: false`) is still refreshed: it will be the docs once it ships.
- Drift you cannot verify goes in the PR description as an open question, not into the post.
