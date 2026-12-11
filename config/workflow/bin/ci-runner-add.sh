#!/bin/sh
# Register <ssh-host> as a self-hosted GitHub Actions runner in the shared bn-ci pool.
# Usage: ci-runner-add.sh <ssh-host> [owner/repo]
# The runner gets its own user so CI jobs never run with access to the host owner's files.
# Needs passwordless sudo on the host. Idempotent: an already-configured host is left alone.
set -eu
host=${1:?usage: ci-runner-add.sh <ssh-host> [owner/repo]}
repo=${2:-$(gh repo view --json nameWithOwner -q .nameWithOwner)}
version=$(gh api repos/actions/runner/releases/latest -q .tag_name | sed 's/^v//')
token=$(gh api -X POST "repos/$repo/actions/runners/registration-token" -q .token)

ssh "$host" sudo sh -s -- "$repo" "$token" "$version" "$host" <<'EOF'
set -eu
repo=$1 token=$2 version=$3 name=$4 user=ghrunner
id "$user" >/dev/null 2>&1 || useradd --create-home --shell /bin/bash "$user"
dir=/home/$user/actions-runner
if [ -f "$dir/.runner" ]; then
  echo "$name: runner already configured in $dir"
  exit 0
fi
mkdir -p "$dir"
curl -fsSL "https://github.com/actions/runner/releases/download/v$version/actions-runner-linux-x64-$version.tar.gz" |
  tar -xz -C "$dir"
chown -R "$user:" "$dir"
cd "$dir"
sudo -u "$user" ./config.sh --unattended --replace --url "https://github.com/$repo" \
  --token "$token" --name "$name" --labels "bn-ci,$name"
./svc.sh install "$user"
./svc.sh start
EOF
