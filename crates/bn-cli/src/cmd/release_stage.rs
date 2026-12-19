//! Verify the private copy before running either binary or reading its bundled configuration.
use bn_core::release::assets::{core_version, sha256, verify, Catalog};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

pub(super) const TARGET: &str = env!("BN_BUILD_TARGET");

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    pub target: String,
    pub version: String,
    pub revision: String,
    pub manifest_sha256: String,
    pub binaries: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub catalog: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

fn extract(dir: &Path, package: &str, bin: &str) -> io::Result<()> {
    let name = format!("{package}-{TARGET}");
    let output = File::create_new(dir.join(bin))?;
    // Stream one fixed member, never unpack archive-controlled paths or links.
    let status = Command::new("tar")
        .current_dir(dir)
        .env_remove("TAR_OPTIONS")
        .args([
            "-xOJf",
            &format!("{name}.tar.xz"),
            "--",
            &format!("{name}/{bin}"),
        ])
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .status()?;
    if !status.success() || output.metadata()?.len() == 0 {
        return Err(io::Error::other(format!("missing {bin} in {name}")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if package != "workspan-config" {
            output.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
    }
    output.sync_all()
}

pub(crate) fn stage(
    source: &Path,
    digest: &str,
    revision: &str,
    destination: &Path,
) -> io::Result<Vec<String>> {
    let destination = std::path::absolute(destination)?;
    if destination.try_exists()? || destination.is_symlink() {
        return Err(io::Error::other("staging requires a new destination"));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("invalid staging directory"))?;
    let tmp = tempfile::Builder::new()
        .prefix(".workspan-")
        .tempdir_in(parent)?;
    let dir = tmp.path();
    let (files, receipt) = prepare(source, digest, revision, dir, false)?;
    fs::write(dir.join("receipt.json"), serde_json::to_vec(&receipt)?)?;
    // Reserve the destination without replacing a concurrently created file.
    fs::create_dir(&destination)?;
    if let Err(e) = fs::rename(dir, &destination) {
        let _ = fs::remove_dir(&destination);
        return Err(e);
    }
    let _ = tmp.keep();
    Ok(files)
}

pub(super) fn prepare(
    source: &Path,
    digest: &str,
    revision: &str,
    dir: &Path,
    full: bool,
) -> io::Result<(Vec<String>, Receipt)> {
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("expected a full Git commit"));
    }
    let files = verify(source, TARGET, digest)?;
    let manifest = format!("checksums-{TARGET}.txt");
    for file in files.iter().chain([&manifest]) {
        fs::copy(source.join(file), dir.join(file))?;
    }
    // Recheck the private copies before using them: the download directory
    // may have changed between verification and staging.
    verify(dir, TARGET, digest)?;
    let mut hashes = BTreeMap::new();
    let mut bins = vec![("bn-cli", "workspan"), ("bn-mcp", "workspan-mcp")];
    if full {
        bins.push(("tmux-tools", "tmux-git"));
    }
    for (package, bin) in bins {
        extract(dir, package, bin)?;
        hashes.insert(bin.to_owned(), sha256(File::open(dir.join(bin))?)?);
    }
    let version = core_version(dir, revision, TARGET)?;
    let mut receipt = Receipt {
        target: TARGET.into(),
        version,
        revision: revision.into(),
        manifest_sha256: digest.into(),
        binaries: hashes,
        catalog: BTreeMap::new(),
        previous: None,
    };
    if full {
        extract(dir, "workspan-config", "config.json")?;
        let path = dir.join("config.json");
        let catalog: Catalog = serde_json::from_reader(File::open(&path)?)?;
        catalog.validate(revision, &receipt.version, TARGET)?;
        for (name, text) in catalog.files {
            let file = dir.join("repo").join(&name);
            fs::create_dir_all(
                file.parent()
                    .ok_or_else(|| io::Error::other("invalid config path"))?,
            )?;
            fs::write(file, &text)?;
            receipt.catalog.insert(name, sha256(text.as_bytes())?);
        }
        fs::remove_file(path)?;
    }
    for file in files.iter().chain([&manifest]) {
        fs::remove_file(dir.join(file))?;
    }
    Ok((files, receipt))
}
