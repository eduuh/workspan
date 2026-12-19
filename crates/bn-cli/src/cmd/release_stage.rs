//! Exercise a verified core install without touching the live binary or shell installer.
use bn_core::release::assets::{core_version, sha256, verify};
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

const TARGET: &str = env!("BN_BUILD_TARGET");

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
        output.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    output.sync_all()
}

pub(crate) fn stage(
    source: &Path,
    digest: &str,
    revision: &str,
    destination: &Path,
) -> io::Result<Vec<String>> {
    if revision.len() != 40 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("expected a full Git commit"));
    }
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
    let files = verify(source, TARGET, digest)?;
    let manifest = format!("checksums-{TARGET}.txt");
    for file in files.iter().chain([&manifest]) {
        fs::copy(source.join(file), dir.join(file))?;
    }
    // Recheck the private copies before using them: the download directory
    // may have changed between verification and staging.
    verify(dir, TARGET, digest)?;
    let mut hashes = std::collections::BTreeMap::new();
    for (package, bin) in [("bn-cli", "workspan"), ("bn-mcp", "workspan-mcp")] {
        extract(dir, package, bin)?;
        hashes.insert(bin, sha256(File::open(dir.join(bin))?)?);
    }
    let version = core_version(dir, revision, TARGET)?;
    let receipt = serde_json::json!({"target": TARGET, "version": version, "revision": revision, "manifest_sha256": digest, "binaries": hashes});
    fs::write(dir.join("receipt.json"), serde_json::to_vec(&receipt)?)?;
    for file in files.iter().chain([&manifest]) {
        fs::remove_file(dir.join(file))?;
    }
    // Reserve the destination without replacing a concurrently created file.
    fs::create_dir(&destination)?;
    if let Err(e) = fs::rename(dir, &destination) {
        let _ = fs::remove_dir(&destination);
        return Err(e);
    }
    let _ = tmp.keep();
    Ok(files)
}
