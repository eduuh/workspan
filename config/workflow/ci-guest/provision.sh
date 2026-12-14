#!/bin/sh
# Provisions the ci-base Lima guest that every Mac CI job clones. Runs as root inside the guest.
# The guest is the isolation boundary: no host mounts, no host Docker socket, no secrets. Lima's
# network maps 192.168.5.2 to the host's loopback (Chrome's debug port, local agents, dev
# databases), so a root-owned nftables filter drops the host and private ranges, and the runner
# user gets neither sudo nor rootful Docker, either of which could lift that filter. Jobs get
# rootless Docker, whose traffic leaves as the runner user and so passes the same filter.
set -eu
export DEBIAN_FRONTEND=noninteractive

apt-get update -q
apt-get install -yq ca-certificates curl gnupg git jq tmux zstd xz-utils unzip zip \
  build-essential pkg-config libssl-dev python3 python3-venv python3-pip \
  nftables uidmap dbus-user-session slirp4netns fzf stow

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
apt-get install -yq docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-ce-rootless-extras gh

# wira360 expects a preinstalled .NET 10 SDK on PATH (its CI never runs setup-dotnet).
curl -fsSL https://dot.net/v1/dotnet-install.sh -o /tmp/dotnet-install.sh
bash /tmp/dotnet-install.sh --channel 10.0 --install-dir /usr/share/dotnet
ln -sf /usr/share/dotnet/dotnet /usr/local/bin/dotnet
echo 'DOTNET_CLI_TELEMETRY_OPTOUT=1' >>/etc/environment

# workspan's e2e lane needs tmux at its workflow floor (scripts/install-tmux.sh); noble has 3.4.
tmux_version=${2:?usage: provision.sh <actions-runner version> <tmux version>}
apt-get install -yq libevent-dev libncurses-dev bison
curl -fsSL "https://github.com/tmux/tmux/releases/download/$tmux_version/tmux-$tmux_version.tar.gz" | tar -xz -C /tmp
(cd "/tmp/tmux-$tmux_version" && ./configure --prefix=/usr/local >/dev/null && make -j"$(nproc)" >/dev/null && make install >/dev/null)
rm -rf "/tmp/tmux-$tmux_version"
apt-get remove -yq tmux

cat >/etc/nftables.conf <<'NFT'
#!/usr/sbin/nft -f
flush ruleset
table inet ci_egress {
  chain output {
    type filter hook output priority 0; policy accept;
    ct state established,related accept
    oifname "lo" accept
    ip daddr 192.168.5.2 udp dport { 53, 67 } accept
    ip daddr 192.168.5.2 tcp dport 53 accept
    ip daddr { 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16 } drop
    ip6 daddr { fc00::/7, fe80::/10 } drop
  }
}
NFT
systemctl enable nftables
systemctl restart nftables

systemctl disable --now docker.service docker.socket containerd.service
id runner >/dev/null 2>&1 || useradd --create-home --shell /bin/bash runner
gpasswd -d runner docker 2>/dev/null || true
rm -f /etc/sudoers.d/runner
uid=$(id -u runner)

# Ubuntu 24.04 confines unprivileged user namespaces; rootlesskit needs one.
cat >/etc/apparmor.d/usr.bin.rootlesskit <<'AA'
abi <abi/4.0>,
include <tunables/global>
"/usr/bin/rootlesskit" flags=(unconfined) {
  userns,
  include if exists <local/usr.bin.rootlesskit>
}
AA
systemctl reload apparmor
loginctl enable-linger runner
systemctl start "user@$uid.service"
sudo -iu runner env XDG_RUNTIME_DIR="/run/user/$uid" \
  DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" dockerd-rootless-setuptool.sh install

# Passed in by the host: the guest's anonymous GitHub API calls hit the rate limit.
version=${1:?usage: provision.sh <actions-runner version> <tmux version>}
dir=/opt/actions-runner
rm -rf "$dir"
mkdir -p "$dir"
curl -fsSL "https://github.com/actions/runner/releases/download/v$version/actions-runner-linux-arm64-$version.tar.gz" |
  tar -xz -C "$dir"
"$dir/bin/installdependencies.sh"
# Job environment: the runner reads .env at start.
cat >"$dir/.env" <<ENV
DOCKER_HOST=unix:///run/user/$uid/docker.sock
TESTCONTAINERS_DOCKER_SOCKET_OVERRIDE=/run/user/$uid/docker.sock
XDG_RUNTIME_DIR=/run/user/$uid
ENV
chown -R runner: "$dir"

apt-get clean
echo "ci-base ready: runner $version, $(dotnet --version), $(docker --version), $(/usr/local/bin/tmux -V)"
