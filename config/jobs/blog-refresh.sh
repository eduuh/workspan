#!/bin/sh
# blog-refresh -- a blog post that drifted from its repo's code gets an agent that refreshes it.
#
# Fired daily by the scheduler (agents/blog-refresh.md), opt-in. `workspan blog stale` lists the
# posts behind their repo; each repo with drifted posts gets one agent in the blog repo, seeded with
# the `blog-refresh` skill and a checklist of the posts and commits. The agent opens a PR and never
# merges it (merging deploys the site). Nothing stale costs one `workspan blog stale`.
#
# A repo is skipped while its refresh PR is open or its agent is live: the posts stay stale on the
# blog's default branch until that PR merges, and a rerun must not open a second one.
#
# Settings (env, or ~/.config/bn/blog-refresh.env):
#   BN_BLOG_REFRESH_AGENT  harness                          (default: the configured one)
#   BN_BLOG_REFRESH_MAX    agents of this lane live at once (default: 1)
#   BN_BLOG_REPO           the blog repo                    (default: bits-and-atoms)
#   BN_LANE_REPORT_TO      repo:branch to tell when an agent starts
#   BN_LANE_DRYRUN=1       print instead of dispatching
# Kill switch: ~/.bn/blog-refresh.off
set -u
. "$(dirname "$0")/lib/lanes.sh"
lane_init blog-refresh

MAX="${BN_BLOG_REFRESH_MAX:-1}"
BLOG="${BN_BLOG_REPO:-bits-and-atoms}"

stale=$("$BN" blog stale --json 2>/dev/null) || { lane_log "blog-refresh: workspan blog stale failed"; exit 0; }
repos=$(printf '%s' "$stale" | jq -r '[.data.stale[]? | select(.kind == "post") | .repo] | unique | .[]')
[ -n "$repos" ] || { lane_log "blog-refresh: no post behind its code"; exit 0; }

open=$(gh pr list -R "$OWNER/$BLOG" --state open --limit 100 --json headRefName \
  --jq '.[].headRefName | select(startswith("blogrefresh/"))' 2>/dev/null)
running=$(lane_live blogrefresh "$BLOG")
started=0
lane_clone "$BLOG" || { lane_log "blog-refresh: could not clone $BLOG"; exit 0; }

for repo in $repos; do
  printf '%s\n' "$open" | grep -q "^blogrefresh/$repo-" && { lane_log "blog-refresh: $repo has a refresh PR open"; continue; }
  printf '%s' "$LANE_LIVE" | jq -e --arg p "blogrefresh[-/]$repo-" \
    '[.data.agents[]? | select(.branch | test("^" + $p)) | select(.state != "done" and .state != "gone")] | length > 0' >/dev/null \
    && { lane_log "blog-refresh: $repo already has an agent"; continue; }
  [ $((running + started)) -lt "$MAX" ] || { lane_log "blog-refresh: $MAX agent(s) live; $repo waits for the next run"; continue; }

  steps=$(printf '%s' "$stale" | jq -r --arg r "$repo" '.data.stale[] | select(.kind == "post" and .repo == $r)
    | "\(.slug)\(if .draft then " (draft)" else "" end): \(.commits | length) commit(s) in \($r) since \(.sha): "
      + ([.commits[:15][] | split(" ")[0]] | join(" "))
      + (if (.commits | length) > 15 then " ..." else "" end)')
  if lane_dispatch "$BLOG" "blogrefresh/$repo-$(lane_stamp)" blog-refresh \
      "Refresh the $BLOG posts that document $repo; the commits are in $repo." "$steps"; then
    lane_report "blog-refresh: $(printf '%s\n' "$steps" | wc -l | tr -d ' ') $repo post(s) behind the code; an agent is on it"
    started=$((started + 1))
  fi
done
exit 0
