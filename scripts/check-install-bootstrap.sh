#!/usr/bin/env bash
# `curl … | bash` gives install.sh no file and no checkout: it must clone one into the worktree
# layout and hand over to that clone's install.sh with the same flags, and a re-run must reuse it.
set -euo pipefail
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_COUNT=0

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
fail() { echo "check-install-bootstrap: $*" >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

src="$tmp/src"
git init -q -b main "$src"
cat > "$src/install.sh" <<'EOF'
#!/usr/bin/env bash
echo "$PWD $(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd) $*" >> "$RAN_LOG"
EOF
git -C "$src" add install.sh
git -C "$src" -c user.name=t -c user.email=t@example.com commit -qm init

export WT_ROOT="$tmp/projects" WORKSPAN_REPO_URL="$src" RAN_LOG="$tmp/ran" HOME="$tmp/home"
mkdir -p "$HOME"

bash -s -- --core < "$repo/install.sh" > "$tmp/out" 2>&1 || { cat "$tmp/out" >&2; fail "piped run failed"; }
main="$WT_ROOT/worktree/workspan/main"
[ -d "$WT_ROOT/bare/workspan.git" ] || fail "no bare clone at \$WT_ROOT/bare/workspan.git"
[ "$(git -C "$main" rev-parse --abbrev-ref HEAD)" = main ] || fail "no main worktree at $main"
grep -qx ".* $main --core" "$RAN_LOG" || fail "clone's install.sh not run with the flags: $(cat "$RAN_LOG")"

echo 'echo second >> "$RAN_LOG"' >> "$src/install.sh"
git -C "$src" -c user.name=t -c user.email=t@example.com commit -qam update
bash -s < "$repo/install.sh" > "$tmp/out" 2>&1 || { cat "$tmp/out" >&2; fail "re-run failed"; }
[ "$(grep -c . "$RAN_LOG")" -eq 3 ] && grep -qx second "$RAN_LOG" ||
  fail "re-run did not fast-forward the existing clone: $(cat "$RAN_LOG")"

echo "check-install-bootstrap: ok"
