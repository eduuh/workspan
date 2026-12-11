# noreply-gate.sh — sourced by draft-pr.sh and autopush.sh (commit-privacy for automated pushes).
#
# noreply_gate: succeed only if every commit this repo is about to publish — reachable from HEAD
# but on no remote yet — has a GitHub noreply author AND committer address, as stored in the
# commit (%ae/%ce, not mailmap). Commits already on a remote (e.g. others' work merged from main)
# are not ours to judge. Applies to GitHub origins only; other remotes pass. On failure prints the
# offending short shas (never the addresses) to stderr.
noreply_gate() {
  case "$(git remote get-url origin 2>/dev/null)" in *github.com*) ;; *) return 0 ;; esac
  local bad
  bad=$(git log --format='%h %ae %ce' HEAD --not --remotes 2>/dev/null |
    awk '$2 !~ /@users\.noreply\.github\.com$/ || $3 !~ /@users\.noreply\.github\.com$/ { print $1 }')
  [ -z "$bad" ] && return 0
  printf 'noreply gate: unpublished commit(s) with a non-noreply address: %s\n' "$(echo $bad)" >&2
  return 1
}
