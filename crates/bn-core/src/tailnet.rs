//! The tailnet as the mesh: which of your Tailscale devices are mesh machines, and the ssh
//! config that reaches them.
//!
//! Pure: [`parse_status`] reads `tailscale status --json`, and [`ssh_block`] /
//! [`known_hosts_lines`] render what `workspan machine tailnet --sync` writes. Every machine is
//! keyed by its OS hostname (`HostName`, the name devtunnel and `hostname -s` use) and reached by
//! its MagicDNS name, so a tailnet rename (`edd` → `edd-1`) does not rename the machine.
//!
//! A peer's name and keys come from the netmap, which another device can influence, so anything
//! that does not look like a plain hostname or an ssh public key is dropped here, before it can
//! reach an ssh config.

use serde::Deserialize;

/// Opening and closing markers of the managed ssh-config block for one machine.
pub const BLOCK_OPEN: &str = "# >>> bn tailnet ";
pub const BLOCK_CLOSE: &str = "# <<< bn tailnet ";

/// The known-hosts file the blocks point at, relative to `~/.ssh`.
pub const KNOWN_HOSTS_FILE: &str = "bn_tailnet_known_hosts";

/// One device on the tailnet, reduced to what the mesh needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// OS hostname, lowercased: the machine's mesh name.
    pub name: String,
    /// MagicDNS name without the trailing dot: what ssh connects to.
    pub dns: String,
    pub os: String,
    pub online: bool,
    pub tagged: bool,
    pub user_id: i64,
    /// `ssh-<type> <base64>` lines published for Tailscale SSH.
    pub host_keys: Vec<String>,
    /// Tailscale's Taildrop verdict for this peer; 1 means it can receive files.
    pub taildrop: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tailnet {
    pub me: Peer,
    pub peers: Vec<Peer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawStatus {
    backend_state: String,
    #[serde(rename = "Self")]
    me: Option<RawPeer>,
    #[serde(default)]
    peer: std::collections::BTreeMap<String, RawPeer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawPeer {
    #[serde(default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(rename = "UserID", default)]
    user_id: i64,
    #[serde(rename = "sshHostKeys", default)]
    ssh_host_keys: Option<Vec<String>>,
    #[serde(default)]
    taildrop_target: i64,
}

/// A name that is safe as an ssh `Host` alias and a file-name part: letters, digits, dashes.
fn plain_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `ssh-ed25519 AAAA…` and the like: a key type, one space, base64. Nothing that could add a
/// second line or an option to known_hosts.
fn plain_key(s: &str) -> bool {
    let Some((kind, b64)) = s.split_once(' ') else {
        return false;
    };
    (kind.starts_with("ssh-") || kind.starts_with("ecdsa-"))
        && kind.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !b64.is_empty()
        && b64
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
}

impl RawPeer {
    fn into_peer(self) -> Option<Peer> {
        let name = self.host_name.to_ascii_lowercase();
        let dns = self.dns_name.trim_end_matches('.').to_ascii_lowercase();
        let dns_ok = !dns.is_empty() && dns.split('.').all(plain_name);
        (plain_name(&name) && dns_ok).then(|| Peer {
            name,
            dns,
            os: self.os,
            online: self.online,
            tagged: self.tags.is_some_and(|t| !t.is_empty()),
            user_id: self.user_id,
            host_keys: self
                .ssh_host_keys
                .unwrap_or_default()
                .into_iter()
                .filter(|k| plain_key(k))
                .collect(),
            taildrop: self.taildrop_target,
        })
    }
}

/// The tailnet as `tailscale status --json` reports it; `None` when the output does not parse or
/// Tailscale is not running (logged out, stopped). Peers whose names are not plain hostnames are
/// left out.
pub fn parse_status(json: &str) -> Option<Tailnet> {
    let raw: RawStatus = serde_json::from_str(json).ok()?;
    if raw.backend_state != "Running" {
        return None;
    }
    Some(Tailnet {
        me: raw.me?.into_peer()?,
        peers: raw
            .peer
            .into_values()
            .filter_map(RawPeer::into_peer)
            .collect(),
    })
}

impl Tailnet {
    /// The devices that may be mesh machines: yours, untagged, linux or macOS, not this one.
    /// Two devices with one hostname (a rebuilt machine whose old node lingers) count once,
    /// the online one first. Sorted by name, so the written config is stable.
    pub fn mesh_candidates(&self) -> Vec<&Peer> {
        let mut out: Vec<&Peer> = self
            .peers
            .iter()
            .filter(|p| p.user_id == self.me.user_id && !p.tagged)
            .filter(|p| matches!(p.os.as_str(), "linux" | "macOS"))
            .filter(|p| p.name != self.me.name)
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name).then(b.online.cmp(&a.online)));
        out.dedup_by(|later, first| later.name == first.name);
        out
    }

    /// A device on your tailnet by mesh name or MagicDNS short name, for Taildrop.
    pub fn find(&self, name: &str) -> Option<&Peer> {
        let name = name.to_ascii_lowercase();
        let short = |p: &&Peer| p.dns.split('.').next() == Some(name.as_str());
        let mine = |p: &&Peer| p.user_id == self.me.user_id;
        let mut hits: Vec<&Peer> = self
            .peers
            .iter()
            .filter(mine)
            .filter(|p| p.name == name)
            .collect();
        if hits.is_empty() {
            hits = self.peers.iter().filter(mine).filter(short).collect();
        }
        hits.sort_by_key(|p| std::cmp::Reverse(p.online));
        hits.into_iter().next()
    }
}

/// The ssh-config block that reaches `peer` as `user`. Trust is pinned to the keys in
/// [`KNOWN_HOSTS_FILE`] (from the netmap), so no first connection is taken on faith.
pub fn ssh_block(peer: &Peer, user: &str) -> String {
    format!(
        "{BLOCK_OPEN}{name} >>>\n\
         Host {name}\n\
         \x20 HostName {dns}\n\
         \x20 User {user}\n\
         \x20 UserKnownHostsFile ~/.ssh/{KNOWN_HOSTS_FILE}\n\
         \x20 StrictHostKeyChecking yes\n\
         \x20 ConnectTimeout 8\n\
         \x20 ServerAliveInterval 15\n\
         \x20 ServerAliveCountMax 3\n\
         \x20 ControlMaster auto\n\
         \x20 ControlPath ~/.ssh/cm-%C\n\
         \x20 ControlPersist 10m\n\
         {BLOCK_CLOSE}{name} <<<\n",
        name = peer.name,
        dns = peer.dns,
    )
}

/// The known_hosts content for `peers`: each key under the MagicDNS name ssh connects to.
pub fn known_hosts_lines(peers: &[&Peer]) -> String {
    peers
        .iter()
        .flat_map(|p| p.host_keys.iter().map(move |k| format!("{} {k}\n", p.dns)))
        .collect()
}

/// `config` without the managed block for `name` (and the blank line before it).
pub fn remove_block(config: &str, name: &str) -> String {
    let open = format!("{BLOCK_OPEN}{name} >>>");
    let close = format!("{BLOCK_CLOSE}{name} <<<");
    let mut out: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in config.lines() {
        if line.trim_end() == open {
            skipping = true;
            if out.last().is_some_and(|l| l.trim().is_empty()) {
                out.pop();
            }
        } else if skipping {
            skipping = line.trim_end() != close;
        } else {
            out.push(line);
        }
    }
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// `config` with `block` in place of any block for `name`, appended at the end.
pub fn upsert_block(config: &str, name: &str, block: &str) -> String {
    let mut s = remove_block(config, name);
    if !s.is_empty() {
        s.push('\n');
    }
    s.push_str(block);
    s
}

/// The `User` of `name`'s managed block in `config`: the login that the last sync wrote.
pub fn block_user(config: &str, name: &str) -> Option<String> {
    let open = format!("{BLOCK_OPEN}{name} >>>");
    let close = format!("{BLOCK_CLOSE}{name} <<<");
    config
        .lines()
        .skip_while(|l| l.trim_end() != open)
        .take_while(|l| l.trim_end() != close)
        .find_map(|l| l.trim().strip_prefix("User ").map(|u| u.trim().to_string()))
}

/// The machines that have a managed tailnet block in `config`.
pub fn managed_names(config: &str) -> Vec<String> {
    config
        .lines()
        .filter_map(|l| l.trim_end().strip_prefix(BLOCK_OPEN)?.strip_suffix(" >>>"))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shaped like real `tailscale status --json` output; names, ids and keys are made up.
    const STATUS: &str = r#"{
      "BackendState": "Running",
      "Self": {"HostName": "laptop", "DNSName": "laptop-1.example.ts.net.", "OS": "linux",
               "Online": true, "UserID": 7},
      "Peer": {
        "k1": {"HostName": "Station", "DNSName": "station.example.ts.net.", "OS": "linux",
               "Online": true, "UserID": 7, "TaildropTarget": 1,
               "sshHostKeys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA", "ecdsa-sha2-nistp256 AAAAE2Vj=",
                               "ssh-ed25519 AAAA\nevil.example.ts.net ssh-rsa AAAA"]},
        "k2": {"HostName": "laptop", "DNSName": "laptop.example.ts.net.", "OS": "linux",
               "Online": false, "UserID": 7},
        "k3": {"HostName": "mac", "DNSName": "mac.example.ts.net.", "OS": "macOS",
               "Online": false, "UserID": 7, "TaildropTarget": 5},
        "k4": {"HostName": "phone", "DNSName": "phone.example.ts.net.", "OS": "iOS",
               "Online": true, "UserID": 7, "TaildropTarget": 1},
        "k5": {"HostName": "ci", "DNSName": "ci.example.ts.net.", "OS": "linux",
               "Online": true, "UserID": 9, "Tags": ["tag:ci"]},
        "k6": {"HostName": "friend", "DNSName": "friend.example.ts.net.", "OS": "linux",
               "Online": true, "UserID": 8},
        "k7": {"HostName": "-oProxyCommand=x", "DNSName": "bad.example.ts.net.", "OS": "linux",
               "Online": true, "UserID": 7},
        "k8": {"HostName": "old", "DNSName": "old.example.ts.net.", "OS": "linux",
               "Online": false, "UserID": 7},
        "k9": {"HostName": "old", "DNSName": "old-1.example.ts.net.", "OS": "linux",
               "Online": true, "UserID": 7}
      }
    }"#;

    fn names(peers: &[&Peer]) -> Vec<String> {
        peers
            .iter()
            .map(|p| format!("{}={}", p.name, p.dns))
            .collect()
    }

    #[test]
    fn mesh_machines_are_your_own_untagged_linux_and_mac_devices_but_this_one() {
        let t = parse_status(STATUS).unwrap();
        assert_eq!(t.me.name, "laptop");
        assert_eq!(
            names(&t.mesh_candidates()),
            [
                "mac=mac.example.ts.net",
                "old=old-1.example.ts.net",
                "station=station.example.ts.net"
            ]
        );
    }

    #[test]
    fn a_name_or_key_that_could_inject_into_ssh_config_is_dropped() {
        let t = parse_status(STATUS).unwrap();
        assert!(t.peers.iter().all(|p| p.name != "-oproxycommand=x"));
        let station = t.find("station").unwrap();
        assert_eq!(station.host_keys.len(), 2, "{:?}", station.host_keys);
    }

    #[test]
    fn a_stopped_or_unreadable_tailscale_is_no_tailnet() {
        assert!(parse_status(&STATUS.replace("\"Running\"", "\"NeedsLogin\"")).is_none());
        assert!(parse_status("tailscale is not running").is_none());
    }

    #[test]
    fn find_takes_the_mesh_name_or_the_magicdns_name_and_prefers_online() {
        let t = parse_status(STATUS).unwrap();
        assert_eq!(t.find("old").unwrap().dns, "old-1.example.ts.net");
        assert_eq!(t.find("PHONE").unwrap().name, "phone");
        assert_eq!(t.find("old-1").unwrap().name, "old");
        assert!(t.find("friend").is_none(), "another user's device");
    }

    #[test]
    fn the_block_pins_trust_to_the_netmap_keys() {
        let t = parse_status(STATUS).unwrap();
        let block = ssh_block(t.find("station").unwrap(), "dush");
        assert_eq!(
            block,
            "# >>> bn tailnet station >>>\nHost station\n  HostName station.example.ts.net\n  User dush\n\
             \x20 UserKnownHostsFile ~/.ssh/bn_tailnet_known_hosts\n  StrictHostKeyChecking yes\n\
             \x20 ConnectTimeout 8\n  ServerAliveInterval 15\n  ServerAliveCountMax 3\n  ControlMaster auto\n\
             \x20 ControlPath ~/.ssh/cm-%C\n  ControlPersist 10m\n# <<< bn tailnet station <<<\n"
        );
        assert_eq!(
            known_hosts_lines(&t.mesh_candidates()),
            "station.example.ts.net ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\n\
             station.example.ts.net ecdsa-sha2-nistp256 AAAAE2Vj=\n"
        );
    }

    #[test]
    fn the_last_written_login_user_is_read_back_from_its_own_block() {
        let t = parse_status(STATUS).unwrap();
        let config = upsert_block(
            &upsert_block(
                "Host x\n  User other\n",
                "station",
                &ssh_block(t.find("station").unwrap(), "dush"),
            ),
            "mac",
            &ssh_block(t.find("mac").unwrap(), "me"),
        );
        assert_eq!(block_user(&config, "station").as_deref(), Some("dush"));
        assert_eq!(block_user(&config, "mac").as_deref(), Some("me"));
        assert_eq!(block_user(&config, "x"), None, "only managed blocks count");
        assert_eq!(block_user(&config, "absent"), None);
    }

    #[test]
    fn upsert_replaces_only_its_own_block_and_is_idempotent() {
        let t = parse_status(STATUS).unwrap();
        let block = ssh_block(t.find("station").unwrap(), "dush");
        let base = "Host github.com\n  User git\n\n# >>> bn mesh station >>>\nHost station\n# <<< bn mesh station <<<\n";
        let once = upsert_block(base, "station", &block);
        assert_eq!(upsert_block(&once, "station", &block), once);
        assert!(once.starts_with(base));
        assert_eq!(managed_names(&once), ["station"]);
        assert_eq!(remove_block(&once, "station"), base);
    }
}
