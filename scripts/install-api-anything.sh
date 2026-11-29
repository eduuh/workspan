#!/usr/bin/env bash

# api-anything (npm `api-anything`) turns websites into JSON reads agents call over MCP. Sourced by
# install.sh and its check. Full mode runs its own `setup`, which connects the MCP server and skill
# to every agent it finds (Claude Code, Codex, Claude Desktop, Cursor, Gemini CLI, VS Code) and is
# idempotent. Sharing stays off: catalog reads work, nothing learned here is published or reported.
# The version is pinned (BN_API_ANYTHING_VERSION) and `--pin` writes that same version into each
# agent's MCP entry, so no machine runs an unreviewed release; bump it here after reviewing one.
# Set BN_SKIP_API_ANYTHING=1 to skip.
#
# Best-effort, same posture as graphify: no Node 22.13+ or a failed setup is a warning, never fatal,
# and setup is fed no stdin so a prompt cannot hang an unattended install.

BN_API_ANYTHING_VERSION="0.5.0"

bn_install_api_anything() {
  local version major minor out
  if [ "${BN_SKIP_API_ANYTHING:-0}" = "1" ]; then
    echo "Skipped api-anything (BN_SKIP_API_ANYTHING=1)."
    return 0
  fi
  if ! command -v node >/dev/null 2>&1 || ! command -v npx >/dev/null 2>&1; then
    echo "note: node/npx not found; api-anything not set up (install Node 22.13+, re-run ./install.sh)." >&2
    return 0
  fi
  version=$(node --version 2>/dev/null || true)
  version=${version#v}
  major=${version%%.*}
  minor=${version#*.}
  minor=${minor%%.*}
  case "$major$minor" in
    *[!0-9]* | "")
      echo "note: could not read the Node version; api-anything not set up." >&2
      return 0
      ;;
  esac
  if [ "$major" -lt 22 ] || { [ "$major" -eq 22 ] && [ "$minor" -lt 13 ]; }; then
    echo "note: Node $version is older than 22.13; api-anything not set up." >&2
    return 0
  fi
  echo "Setting up api-anything@$BN_API_ANYTHING_VERSION for every agent found…"
  # Keep setup's human summary (which agents and config files changed); drop its JSON line.
  if out=$(npx -y "api-anything@$BN_API_ANYTHING_VERSION" setup --agents all --no-share --pin </dev/null 2>&1); then
    printf '%s\n' "$out" | grep -v '^{' | sed 's/^/  /'
  else
    printf '%s\n' "$out" | tail -5 | sed 's/^/  /' >&2
    echo "warning: api-anything setup did not finish — re-run: npx -y api-anything@$BN_API_ANYTHING_VERSION setup --agents all --no-share --pin" >&2
  fi
}
