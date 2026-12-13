#!/bin/sh
# Provisions the ci-base Lima guest that every Mac CI job clones. Runs as root inside the guest.
# The guest is the isolation boundary: it has no host mounts, no host Docker socket and no secrets,
# so the runner user may have sudo and Docker inside it.
set -eu
export DEBIAN_FRONTEND=noninteractive

apt-get update -q
apt-get install -yq ca-certificates curl gnupg git jq tmux zstd xz-utils unzip zip \
  build-essential pkg-config libssl-dev python3 python3-venv python3-pip

install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg -o /etc/apt/keyrings/gh.gpg
# shellcheck source=/dev/null
. /etc/os-release
arch=$(dpkg --print-architecture)
echo "deb [arch=$arch signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu $VERSION_CODENAME stable" \
  >/etc/apt/sources.list.d/docker.list
echo "deb [arch=$arch signed-by=/etc/apt/keyrings/gh.gpg] https://cli.github.com/packages stable main" \
  >/etc/apt/sources.list.d/gh.list
apt-get update -q
apt-get install -yq docker-ce docker-ce-cli containerd.io docker-buildx-plugin gh

# wira360 expects a preinstalled .NET 10 SDK on PATH (its CI never runs setup-dotnet).
curl -fsSL https://dot.net/v1/dotnet-install.sh -o /tmp/dotnet-install.sh
bash /tmp/dotnet-install.sh --channel 10.0 --install-dir /usr/share/dotnet
ln -sf /usr/share/dotnet/dotnet /usr/local/bin/dotnet
echo 'DOTNET_CLI_TELEMETRY_OPTOUT=1' >>/etc/environment

id runner >/dev/null 2>&1 || useradd --create-home --shell /bin/bash runner
usermod -aG docker runner
echo 'runner ALL=(ALL) NOPASSWD:ALL' >/etc/sudoers.d/runner
chmod 0440 /etc/sudoers.d/runner

version=$(curl -fsSL https://api.github.com/repos/actions/runner/releases/latest | jq -r .tag_name | sed 's/^v//')
dir=/opt/actions-runner
rm -rf "$dir"
mkdir -p "$dir"
curl -fsSL "https://github.com/actions/runner/releases/download/v$version/actions-runner-linux-arm64-$version.tar.gz" |
  tar -xz -C "$dir"
"$dir/bin/installdependencies.sh"
chown -R runner: "$dir"

apt-get clean
echo "ci-base ready: runner $version, $(dotnet --version), $(docker --version)"
