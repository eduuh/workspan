use bn_core::flock::{self, FlockOutcome, LockGuard};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(super) fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)
}

pub(crate) fn lock(dir: &Path) -> io::Result<LockGuard> {
    private_dir(dir)?;
    let file = flock::open_lock_file(&dir.join(".workspan.lock")).map_err(io::Error::other)?;
    match flock::lock(&file) {
        FlockOutcome::Acquired => Ok(LockGuard::new(file)),
        FlockOutcome::Held => Err(io::Error::other("SSH settings are busy")),
        FlockOutcome::Failed(reason) => Err(io::Error::other(reason)),
    }
}

pub(crate) fn read(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => Ok(String::new()),
        result => result,
    }
}

pub(crate) fn write(path: &Path, text: &str) -> io::Result<bool> {
    if path.exists() && read(path)? == text {
        return Ok(false);
    }
    // Stowed settings can be symlinks. Rename next to the real file without
    // replacing the link or using a predictable temporary filename.
    let path = if path.is_symlink() {
        path.canonicalize()?
    } else {
        PathBuf::from(path)
    };
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing settings directory"))?;
    private_dir(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    if path.exists() {
        temp.as_file()
            .set_permissions(path.metadata()?.permissions())?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(true)
}

fn blocks(config: &str) -> io::Result<BTreeMap<&str, std::ops::Range<usize>>> {
    let mut blocks = BTreeMap::new();
    let mut current = None;
    let mut offset = 0;
    for raw in config.split_inclusive('\n') {
        let line = raw.trim_end();
        if let Some(start) = line.strip_prefix("# >>> bn ") {
            let name = start
                .strip_suffix(" >>>")
                .ok_or_else(|| io::Error::other("invalid managed SSH section"))?;
            if current.replace((name, offset)).is_some() {
                return Err(io::Error::other("overlapping managed SSH sections"));
            }
        } else if let Some(end) = line.strip_prefix("# <<< bn ") {
            let Some((name, start)) = current.take() else {
                return Err(io::Error::other("unexpected end of managed SSH section"));
            };
            if end.strip_suffix(" <<<") != Some(name)
                || blocks.insert(name, start..offset + raw.len()).is_some()
            {
                return Err(io::Error::other("mismatched managed SSH sections"));
            }
        }
        offset += raw.len();
    }
    if current.is_some() {
        return Err(io::Error::other("unterminated managed SSH section"));
    }
    Ok(blocks)
}

pub(crate) fn validate_blocks(config: &str, _kind: &str) -> io::Result<()> {
    blocks(config).map(drop)
}

pub(super) fn section<'a>(config: &'a str, key: &str) -> io::Result<Option<&'a str>> {
    Ok(blocks(config)?.remove(key).map(|span| &config[span]))
}

pub(super) fn replace(config: &str, key: &str, body: &str) -> io::Result<String> {
    let span = blocks(config)?
        .remove(key)
        .unwrap_or(config.len()..config.len());
    let mut result = config[..span.start].to_string();
    if !body.is_empty() {
        if !result.is_empty() && !result.ends_with('\n') {
            result.push('\n');
        }
        result.push_str(&format!(
            "# >>> bn {key} >>>\n{}\n# <<< bn {key} <<<\n",
            body.trim_end()
        ));
    }
    result.push_str(&config[span.end..]);
    Ok(result)
}

// OpenSSH combines matching stanzas, so merely moving the tailnet stanza
// first would still inherit the tunnel's port and HostKeyAlias. Negate the
// inactive alias while leaving a tunnel's other nicknames usable.
pub(super) fn select_routes(config: &str, peers: &BTreeMap<String, bool>) -> io::Result<String> {
    let sections = blocks(config)?;
    let mut result = config.to_owned();
    for key in sections.keys() {
        let Some((kind, name)) = key.split_once(' ') else {
            continue;
        };
        if !matches!(kind, "tailnet" | "mesh" | "tunnel") || !valid_name(name, 63) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let primary = format!("tailnet {lower}");
        let fallback = sections.keys().any(|s| {
            s.split_once(' ').is_some_and(|(kind, n)| {
                matches!(kind, "mesh" | "tunnel") && n.eq_ignore_ascii_case(name)
            })
        });
        let reachable = peers.get(&lower).copied();
        if !fallback || reachable.is_none() && sections.contains_key(primary.as_str()) {
            continue;
        }
        let disabled = sections.contains_key(primary.as_str())
            && (kind == "tailnet") != reachable.unwrap_or(false);
        let Some(current) = section(&result, key)? else {
            continue;
        };
        let mut new = String::new();
        for raw in current.split_inclusive('\n') {
            let line = raw.trim_end_matches(['\r', '\n']);
            let suffix = &raw[line.len()..];
            if line.starts_with(&format!("Host {name}")) {
                let negate = format!(" !{name}");
                new.push_str(line.strip_suffix(&negate).unwrap_or(line));
                if disabled {
                    new.push_str(&negate);
                }
            } else if let Some((aliases, exec)) = line
                .strip_prefix("Match originalhost ")
                .and_then(|s| s.split_once(" exec "))
            {
                let negate = format!(",!{name}");
                new.push_str("Match originalhost ");
                new.push_str(aliases.strip_suffix(&negate).unwrap_or(aliases));
                if disabled {
                    new.push_str(&negate);
                }
                new.push_str(" exec ");
                new.push_str(exec);
            } else {
                new.push_str(line);
            }
            new.push_str(suffix);
        }
        result = result.replacen(current, &new, 1);
    }
    Ok(result)
}

pub(super) fn path(variable: &str, file: &str) -> PathBuf {
    std::env::var_os(variable)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".config/bn")
                .join(file)
        })
}

pub(super) fn values(path: &Path) -> io::Result<BTreeMap<String, String>> {
    if !path.try_exists()? && !path.is_symlink() {
        return Ok(BTreeMap::new());
    }
    let out = crate::git::git_command(&["config", "--file"])
        .arg(path)
        .args(["--null", "--list", "--no-includes"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("cannot parse {}", path.display())));
    }
    let text = String::from_utf8(out.stdout).map_err(io::Error::other)?;
    Ok(text
        .split_terminator('\0')
        .map(|item| {
            let (key, value) = item.split_once('\n').unwrap_or((item, "true"));
            (key.to_owned(), value.to_owned())
        })
        .collect())
}

// Git understands the existing file's quoting and comments. Stage every key
// together so a keeper never sees half of a join or a new port with an old host.
pub(super) fn update(path: &Path, changes: &[(&str, Option<&str>)]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing settings directory"))?;
    private_dir(dir)?;
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(read(path)?.as_bytes())?;
    for &(key, value) in changes {
        let mut cmd = crate::git::git_command(&["config", "--file"]);
        cmd.arg(staged.path());
        if let Some(value) = value {
            cmd.args(["--replace-all", key, value]);
        } else {
            cmd.args(["--unset-all", key]);
        }
        let status = cmd.status()?;
        if !(status.success() || value.is_none() && status.code() == Some(5)) {
            return Err(io::Error::other(format!("cannot update {key}")));
        }
    }
    write(path, &read(staged.path())?)?;
    Ok(())
}

pub(super) fn valid_name(name: &str, max: usize) -> bool {
    name.len() <= max
        && !name.is_empty()
        && !name.starts_with('-')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

pub(super) fn public_key(line: &str) -> io::Result<String> {
    let mut fields = line.split_whitespace();
    let kind = fields.next().unwrap_or("");
    let data = fields.next().unwrap_or("");
    if line.trim_end().contains(['\r', '\n'])
        || !matches!(
            kind,
            "ssh-ed25519"
                | "ssh-rsa"
                | "ecdsa-sha2-nistp256"
                | "ecdsa-sha2-nistp384"
                | "ecdsa-sha2-nistp521"
        )
        || data.is_empty()
        || !data
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
    {
        return Err(io::Error::other("invalid SSH public key"));
    }
    Ok(format!("{kind} {data}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tailnet_route_does_not_inherit_a_tunnel_port_or_host_key_alias() {
        let tunnel = replace("Host mine\n  User me\n","tunnel Box","Match originalhost Box,lab exec \"nc -z -w 1 10.0.0.4 2444\"\n  HostName 10.0.0.4\nHost Box lab\n  Port 2444\n  HostKeyAlias bn-tunnel-Box").unwrap();
        let config = replace(
            &tunnel,
            "tailnet box",
            "Host box\n  HostName box.example.ts.net",
        )
        .unwrap();
        let up = BTreeMap::from([("box".to_owned(), true)]);
        let selected = select_routes(&config, &up).unwrap();
        assert!(selected.contains("Host Box lab !Box\n"));
        assert!(selected.contains("Match originalhost Box,lab,!Box exec"));
        assert_eq!(select_routes(&selected, &up).unwrap(), selected);
        assert_eq!(
            select_routes(&selected, &BTreeMap::new()).unwrap(),
            selected
        );
        let down = select_routes(&selected, &BTreeMap::from([("box".to_owned(), false)])).unwrap();
        assert!(down.starts_with(&tunnel));
        assert!(down.contains("Host box !box\n"));
    }
}
