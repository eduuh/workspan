#!/usr/bin/env bash
# guard-git-legacy.sh — the shell guard, kept only as guard-git.sh's fallback for a workspan binary
# that predates `workspan hook guard-git`. Delete once every machine runs a release that has it.
#
#
# Reads the hook payload on stdin. Copilot sends {toolName, toolArgs}; Claude sends
# {tool_name, tool_input}. Denies force-push, reset --hard, branch -D, clean -f, bare stash,
# discarding the whole tree (checkout/restore .) and staging it whole (bare add -A / add .).
# Escape hatch: BN_GUARD_OFF=1 (workspan pool cleanup legitimately resets worktrees).
set -u

[ "${BN_GUARD_OFF:-}" = 1 ] && exit 0
unreadable='{"permissionDecision":"deny","permissionDecisionReason":"Workspan guard unavailable","hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Workspan guard unavailable"}}'
command -v jq >/dev/null 2>&1 || { printf '%s\n' "$unreadable"; exit 0; }

payload=$(cat)
cmd=$(printf '%s' "$payload" | jq -r '
  (.tool_input.command // (.toolArgs | if type == "string" then fromjson else . end | .command) // empty)' 2>/dev/null) || { printf '%s\n' "$unreadable"; exit 0; }
[ -n "$cmd" ] || exit 0

# True when some `tmux` invocation in the command would create a session without `-s`: a bare
# `tmux` (its default command is new-session) or `new-session`/`new` lacking the flag.
#
# Quoted strings are data (`echo "tmux new -d"`, a commit message), so they are blanked out,
# except a quote opening the script of `sh -c` / `bash -c`: that is code, kept as its own segment.
# One linear awk pass: a bash character loop is quadratic and blows the hook's 5s timeout on a
# large heredoc. `tail` keeps the last 64 emitted chars, enough to see a preceding `sh -c `.
code_only() {
  printf '%s' "$1" | awk '
    BEGIN { RS = "\001"; SHC = "(^|[[:space:];&|(])(ba|z|da|k)?sh([[:space:]]+-[A-Za-z]+)*[[:space:]]+-[A-Za-z]*c[A-Za-z]*[[:space:]]+$" }
    function emit(t) { printf "%s", t; tail = tail t; if (length(tail) > 64) tail = substr(tail, length(tail) - 63) }
    {
      n = split($0, ch, ""); q = ""
      for (i = 1; i <= n; i++) {
        c = ch[i]
        if (q == "") {
          if (c == "\\") { emit(c ch[i + 1]); i++; continue }
          if (c == "\"" || c == "\047") { q = c; keep = (tail ~ SHC); emit(keep ? "\n" : "_"); continue }
          emit(c)
        } else if (c == q) {
          if (keep) emit("\n")
          q = ""
        } else if (q == "\"" && c == "\\") {
          if (keep) emit(c ch[i + 1])
          i++
        } else if (keep) {
          emit(c)
        }
      }
      print ""
    }'
}

unnamed_tmux_session() {
  local seg rest
  [[ $cmd == *tmux* ]] || return 1
  while IFS= read -r seg; do
    # tmux in command position: segment start (after env/exec/VAR= prefixes) or `$(`. Mentions
    # like `which tmux` or `grep tmux` are not invocations.
    [[ $seg =~ (^[[:space:]]*(\$\(|[A-Za-z_][A-Za-z0-9_]*=[^[:space:]]*[[:space:]]+|(exec|command|env|timeout[[:space:]]+[0-9]+)[[:space:]]+|-u[[:space:]]+[^[:space:]]+[[:space:]]+)*|\$\()tmux([[:space:]]+(.*))?$ ]] || continue
    rest=${BASH_REMATCH[5]:-}
    # `-V` prints the version and exits; it never starts a session, whatever follows it.
    [[ $rest =~ ^-[2CDlNuv]*V ]] && continue
    # Drop tmux's own global flags (-L/-S/-f/-T take a value) to reach the subcommand.
    while [[ $rest =~ ^(-[LSfT][[:space:]]+[^[:space:]]+|-[2CDlNuVv]+)([[:space:]]+(.*))?$ ]]; do
      rest=${BASH_REMATCH[3]:-}
    done
    if [[ -z ${rest//[[:space:]]/} || $rest =~ ^(new-session|new)([[:space:]]|$) ]]; then
      [[ $rest =~ (^|[[:space:]])-[A-Za-z]*s([[:space:]]|=|$) ]] || return 0
    fi
  done < <(code_only "$cmd" | sed -E 's/\\;|;|&&|\|\||\|/\n/g')
  return 1
}

# Each command segment on its own line, quoted text blanked and `sh -c` scripts unwrapped, so a
# commit message naming a command is not one, and `(git ...)`, `$(git ...)` or `x; git ...` is.
segs=$(code_only "$cmd" | sed -E 's/\\;|;|&&|\|\||\||&|\$\(|[()`]/\n/g')
G='(^|[[:space:]/])git[[:space:]]+([^;&|]*[[:space:]])?'
F='([[:space:]]|$)'
has() { printf '%s\n' "$segs" | grep -Eq "$1"; }
lines() { printf '%s\n' "$segs" | grep -E "$1"; }

reason=""
if has "${G}push([[:space:]].*)?[[:space:]](-[A-Za-z0-9]*f[A-Za-z0-9]*|--force|--force-with-lease(=[^[:space:]]*)?|--force-if-includes|--mirror)$F"; then
  reason="force-push"
elif has "${G}push([[:space:]].*)?[[:space:]]\+[^[:space:]]"; then
  reason="force-push (+refspec)"
elif has "${G}push([[:space:]].*)?[[:space:]](-[A-Za-z0-9]*d[A-Za-z0-9]*|--delete|:[^[:space:]]+)$F"; then
  reason="deleting a remote branch"
elif has "${G}reset([[:space:]].*)?[[:space:]]--hard"; then
  reason="reset --hard"
elif has "${G}branch([[:space:]].*)?[[:space:]]-[A-Za-z]*D[A-Za-z]*$F" ||
  lines "${G}branch$F" | grep -E "[[:space:]](-[A-Za-z]*d[A-Za-z]*|--delete)$F" |
    grep -Eq "[[:space:]](-[A-Za-z]*f[A-Za-z]*|--force)$F"; then
  reason="branch -D"
elif has "${G}clean([[:space:]].*)?[[:space:]](-[A-Za-z]*f[A-Za-z]*|--force)$F"; then
  reason="clean -f"
elif has "${G}stash([[:space:]]+(pop|drop|clear|apply))?[[:space:]]*$" ||
  lines "${G}stash([[:space:]]+push)?([[:space:]]+-[^[:space:]]+)*[[:space:]]*$" |
    grep -Evq "[[:space:]](-[A-Za-z]*m[A-Za-z]*|--message(=[^[:space:]]*)?)$F|stash[[:space:]]+(list|show)"; then
  reason="bare git stash (shared across worktrees)"
elif has "${G}checkout([[:space:]].*)?[[:space:]](-[A-Za-z]*f[A-Za-z]*|--force)$F" ||
  lines "${G}(checkout|restore)([[:space:]]+[^[:space:]]+)*[[:space:]]+(\.|\./|:/)[[:space:]]*$" |
    grep -Evq "${G}restore[[:space:]].*(--staged|-S)$F" ||
  lines "${G}restore[[:space:]].*(--worktree|-W)$F" | grep -Eq "[[:space:]](\.|\./|:/)[[:space:]]*$"; then
  reason="discarding every change in the tree (checkout/restore .)"
elif has "${G}add([[:space:]]+-[^[:space:]]+)*[[:space:]]+(-A|--all|\.|\./|:/)([[:space:]]+-[^[:space:]]+)*[[:space:]]*$"; then
  reason="staging the whole tree (git add -A / git add .) — stage only the files you changed"
elif unnamed_tmux_session; then
  reason="tmux session without -s (tmux would number it). Name it after the repo: tmux new-session -d -s <repo>"
fi
[ -n "$reason" ] || exit 0

msg="Blocked by workspan guard: $reason. Ask the user, or set BN_GUARD_OFF=1 for an approved run."
if printf '%s' "$payload" | jq -e 'has("toolName")' >/dev/null 2>&1; then
  jq -n --arg r "$msg" '{permissionDecision: "deny", permissionDecisionReason: $r}'
else
  jq -n --arg r "$msg" '{hookSpecificOutput: {hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: $r}}'
fi
exit 0
