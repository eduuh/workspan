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

# The token rides in the script stream, never in argv, so `ps` on either machine cannot see it.
{ printf "token='%s'\n" "$token"; cat <<'EOF'
set -eu
repo=$1 version=$2 name=$3 user=ghrunner
id "$user" >/dev/null 2>&1 || useradd --create-home --shell /bin/bash "$user"
dir=/home/$user/actions-runner
# Root-owned unit as the marker: ghrunner can delete files in $dir, and must not be able to make
# a rerun execute its own svc.sh as root.
if [ -n "$(ls /etc/systemd/system/actions.runner.*."$name".service 2>/dev/null)" ]; then
  echo "$name: runner already configured in $dir"
  exit 0
fi
# Never install as root into a directory a past CI job could have written: fail closed.
if [ -e "$dir" ] || [ -L "$dir" ]; then
  echo "$name: $dir exists without a runner unit; remove it by hand, then rerun" >&2
  exit 1
fi
mkdir "$dir"
curl -fsSL "https://github.com/actions/runner/releases/download/v$version/actions-runner-linux-x64-$version.tar.gz" |
  tar -xz -C "$dir"
chown -R "$user:" "$dir"
cd "$dir"
export ACTIONS_RUNNER_INPUT_TOKEN="$token"
sudo --preserve-env=ACTIONS_RUNNER_INPUT_TOKEN -u "$user" ./config.sh --unattended --replace \
  --url "https://github.com/$repo" --name "$name" --labels "bn-ci,$name"
./svc.sh install "$user"
./svc.sh start
EOF
} | ssh "$host" sudo sh -s -- "$repo" "$version" "$host"
