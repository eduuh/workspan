#!/usr/bin/env bash
# Exercise only the api-anything phase, with stubbed node/npx: no network or changes to the user's home.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home"
mkdir -p "$HOME" "$tmp/bin"
# shellcheck source=scripts/install-api-anything.sh
source "$repo/scripts/install-api-anything.sh"

fail() { echo "check-install-api-anything: $*" >&2; exit 1; }

cat > "$tmp/bin/node" <<EOF
#!/usr/bin/env bash
echo "v\${NODE_VERSION:-22.13.0}"
EOF
cat > "$tmp/bin/npx" <<EOF
#!/usr/bin/env bash
echo "npx \$*" >> "$tmp/calls"
[ "\${SETUP_FAIL:-0}" != 1 ]
EOF
chmod +x "$tmp/bin/node" "$tmp/bin/npx"
base_path="$tmp/bin:/usr/bin:/bin"

# Supported Node: runs setup for every agent found, sharing off.
(PATH="$base_path"; bn_install_api_anything) > "$tmp/output" 2>&1
grep -qx "npx -y api-anything@$BN_API_ANYTHING_VERSION setup --agents all --no-share --pin" "$tmp/calls" ||
  fail "setup was not run pinned with --agents all --no-share --pin"
[[ "$BN_API_ANYTHING_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "version is not an exact pin"

# A failed setup is a warning, not fatal.
(PATH="$base_path"; SETUP_FAIL=1 bn_install_api_anything) > "$tmp/output" 2>&1 ||
  fail "failed setup was fatal"
grep -q "did not finish" "$tmp/output" || fail "failed setup was not reported"

# Old Node: a note and no setup call.
for old in 22.12.0 20.18.1; do
  : > "$tmp/calls"
  (PATH="$base_path"; NODE_VERSION=$old bn_install_api_anything) > "$tmp/output" 2>&1 ||
    fail "old Node $old was fatal"
  [ ! -s "$tmp/calls" ] || fail "setup ran on Node $old"
  grep -q "older than 22.13" "$tmp/output" || fail "old Node $old was not reported"
done

# Skip must call nothing.
: > "$tmp/calls"
(PATH="$base_path"; BN_SKIP_API_ANYTHING=1 bn_install_api_anything) > "$tmp/output" 2>&1
[ ! -s "$tmp/calls" ] || fail "skip invoked npx"
grep -q "Skipped api-anything" "$tmp/output" || fail "skip was not reported"

# No node: a note, not a failure.
mkdir -p "$tmp/empty"
(PATH="$tmp/empty"; bn_install_api_anything) > "$tmp/output" 2>&1 || fail "missing node was fatal"
grep -q "node/npx not found" "$tmp/output" || fail "missing node was not reported"

echo "check-install-api-anything: ok"
