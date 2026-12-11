#!/usr/bin/env bash
# draft-pr-legacy.sh — the shell version, kept only as draft-pr.sh's fallback for a workspan binary
# that predates its Rust port. Delete once every machine runs a release that has it.
#
#
# Every branch lives on the remote from the start: a fresh worktree has nothing to push, and GitHub
# refuses a PR with no commits beyond its base, so this makes an empty `chore: start <branch>`
# commit, pushes with upstream tracking (which also arms the auto-push hook, autopush.sh), opens a
# draft PR, and records it with `workspan pr <url>` so the branch's local links know it.
#
# Idempotent: a branch that already has a PR only gets that PR recorded. GitHub only for now; any
# other remote is a clean skip (exit 0). Run by the Haiku subagent AGENTS.md describes.
set -euo pipefail

say() { printf 'draft-pr: %s\n' "$*"; }
die() { say "$*" >&2; exit 1; }

branch=$(git symbolic-ref --quiet --short HEAD) || die "detached HEAD — nothing to open a PR for"
base=$(git symbolic-ref --quiet --short refs/remotes/origin/HEAD 2>/dev/null | sed 's#^origin/##')
base=${base:-main}
[ "$branch" = "$base" ] && die "on $base — draft PRs are for feature branches"

case "$(git remote get-url origin 2>/dev/null)" in
  *github.com*) ;;
  *) say "origin is not GitHub — skipped (ADO not supported yet)"; exit 0 ;;
esac
command -v gh >/dev/null || die "gh not installed"

# commit-privacy, before anything can be pushed: the identity a new commit would get, and every
# commit not yet on a remote.
for who in GIT_AUTHOR_IDENT GIT_COMMITTER_IDENT; do
  case "$(git var "$who")" in
    *@users.noreply.github.com\>*) ;;
    *) die "$who is not a GitHub noreply address — set it before publishing" ;;
  esac
done
# shellcheck source=noreply-gate.sh
. "$(dirname "$0")/noreply-gate.sh"
noreply_gate || die "refusing to push"

record() { workspan pr "$1" >/dev/null 2>&1 || say "warning: could not record $1 with workspan pr"; say "$1"; }

if url=$(gh pr view "$branch" --json url -q .url 2>/dev/null) && [ -n "$url" ]; then
  git rev-parse --abbrev-ref '@{u}' >/dev/null 2>&1 || git push -q -u origin "$branch"
  record "$url"
  exit 0
fi

git fetch -q origin "$base"
if [ "$(git rev-list --count "origin/$base..HEAD")" -eq 0 ]; then
  git commit -q --allow-empty -m "chore: start $branch"
fi
git push -q -u origin "$branch"

title=${1:-$branch}
body=$(printf '%s\n\n%s\n' \
  "Tentative draft opened when the worktree was created; commits land here as they are made." \
  "🤖 Generated with [Claude Code](https://claude.com/claude-code)")
url=$(gh pr create --draft --base "$base" --head "$branch" --title "$title" --body "$body")
record "$url"
