//! The packager and offline upgrade check must agree on exactly which bytes are trusted.
use ring::digest::{Context, SHA256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Catalog {
    pub revision: String,
    pub version: String,
    pub target: String,
    pub files: BTreeMap<String, String>,
}

/// Only declarative files in the shipped catalog, never arbitrary archive paths.
pub fn catalog_path(path: &str) -> bool {
    if matches!(
        path,
        "config/AGENTS.md"
            | "config/crons.toml"
            | "config/workflow/tmux-native.conf"
            | "config/workflow/tmux.conf"
            | "config/workflow/tmux-modern.conf"
            | "config/workflow/tmux-3.8.conf"
    ) {
        return true;
    }
    let Some((dir, name)) = path.rsplit_once('/') else {
        return false;
    };
    let extension = match dir {
        "config/agents" | "config/prompts" | "config/reference" => ".md",
        "config/workflow/themes" => ".conf",
        _ => return false,
    };
    name.strip_suffix(extension).is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    })
}

impl Catalog {
    pub fn validate(&self, revision: &str, version: &str, target: &str) -> io::Result<()> {
        if self.revision != revision
            || self.version != version
            || self.target != target
            || !self.files.contains_key("config/crons.toml")
            || !self.files.contains_key("config/workflow/tmux-native.conf")
            || !self.files.keys().any(|p| p.starts_with("config/agents/"))
            || !self.files.keys().any(|p| p.starts_with("config/prompts/"))
            || self.files.keys().any(|p| !catalog_path(p))
        {
            return Err(io::Error::other("invalid or mismatched release catalog"));
        }
        Ok(())
    }
}

/// Only call on locally built binaries or private copies verified against a trusted manifest.
pub fn core_version(dir: &Path, revision: &str, target: &str) -> io::Result<String> {
    let inspect = |bin: &str| {
        let output = Command::new(dir.join(bin))
            .env_clear()
            .env("HOME", dir)
            .arg("--build-id")
            .stdin(Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!("{bin} has no release build ID")));
        }
        let id = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
        check_id(id.trim_end(), bin, revision, target)
    };
    let version = inspect("workspan")?;
    if inspect("workspan-mcp")? != version {
        return Err(io::Error::other(
            "workspan and workspan-mcp versions differ",
        ));
    }
    Ok(version)
}

fn check_id(id: &str, bin: &str, revision: &str, target: &str) -> io::Result<String> {
    let mut fields = id.split(' ');
    let name = fields.next();
    let version = fields.next().unwrap_or_default();
    if name != Some(bin)
        || super::SemVer::parse(version).is_none_or(|v| v.to_tag() != format!("v{version}"))
        || revision.len() != 40
        || !revision.bytes().all(|b| b.is_ascii_hexdigit())
        || fields.next() != Some(revision)
        || fields.next() != Some(target)
        || fields.next().is_some()
    {
        return Err(io::Error::other(format!(
            "{bin} failed its release identity check"
        )));
    }
    Ok(version.to_owned())
}

pub fn sha256(mut reader: impl Read) -> io::Result<String> {
    let mut context = Context::new(&SHA256);
    let mut buf = [0; 16 * 1024];
    loop {
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        context.update(&buf[..count]);
    }
    Ok(context
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub fn verify(dir: &Path, target: &str, expected: &str) -> io::Result<Vec<String>> {
    let manifest = fs::read(dir.join(format!("checksums-{target}.txt")))?;
    if sha256(&manifest[..])? != expected {
        return Err(io::Error::other("release manifest digest mismatch"));
    }
    let mut checked = BTreeSet::new();
    for line in std::str::from_utf8(&manifest)
        .map_err(io::Error::other)?
        .lines()
    {
        let (digest, file) = line
            .split_once("  ")
            .ok_or_else(|| io::Error::other("invalid checksum entry"))?;
        let name = file.strip_prefix("./").unwrap_or(file);
        if !name.ends_with(&format!("-{target}.tar.xz"))
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
            || !checked.insert(name.to_owned())
        {
            return Err(io::Error::other(
                "invalid, duplicate or wrong-platform archive",
            ));
        }
        let path = dir.join(name);
        if !path.symlink_metadata()?.is_file() || sha256(File::open(path)?)? != digest {
            return Err(io::Error::other(format!("archive digest mismatch: {name}")));
        }
    }
    for package in ["bn-cli", "bn-mcp"] {
        let required = format!("{package}-{target}.tar.xz");
        if !checked.contains(&required) {
            return Err(io::Error::other(format!("missing {required}")));
        }
    }
    Ok(checked.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_revision_match_or_swapped_binary_cannot_pass_staging() {
        let revision = "a2058617c5f286ff1295ebae3e65035ba08dfd57";
        let id = format!("workspan 0.6.3 {revision} linux");
        assert_eq!(
            check_id(&id, "workspan", revision, "linux").unwrap(),
            "0.6.3"
        );
        let other = "a2058617c5f20000000000000000000000000000";
        assert!(check_id(&id, "workspan", other, "linux").is_err());
        assert!(check_id(&id, "workspan-mcp", revision, "linux").is_err());
    }

    #[test]
    fn an_archive_and_its_checksum_cannot_be_replaced_together() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("checksums-test.txt");
        let write = |content: &[u8]| {
            let mut body = String::new();
            for package in ["bn-cli", "bn-mcp"] {
                let file = format!("{package}-test.tar.xz");
                fs::write(dir.path().join(&file), content).unwrap();
                body.push_str(&format!("{}  ./{file}\n", sha256(content).unwrap()));
            }
            fs::write(&manifest, &body).unwrap();
            sha256(body.as_bytes()).unwrap()
        };
        let trusted = write(b"first build");
        assert!(verify(dir.path(), "test", &trusted).is_ok());
        fs::write(dir.path().join("bn-cli-test.tar.xz"), b"truncated").unwrap();
        assert!(verify(dir.path(), "test", &trusted).is_err());
        write(b"other build");
        assert!(verify(dir.path(), "test", &trusted).is_err());
    }
}
