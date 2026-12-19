//! CI-only Cargo example: never included in the release binary set.
use bn_core::release::assets::{sha256, verify};
use serde::Deserialize;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    target_directory: std::path::PathBuf,
}
#[derive(Deserialize)]
struct Package {
    name: String,
    targets: Vec<Target>,
}
#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target = env::var("RELEASE_TARGET")?;
    let revision = env::var("GITHUB_SHA")?;
    let version = env::var("BN_RELEASE_VERSION")?;
    let temp = env::var_os("RUNNER_TEMP").ok_or("missing RUNNER_TEMP")?;
    let metadata = Command::new("cargo")
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .output()?;
    if !metadata.status.success() {
        return Err("cargo metadata failed".into());
    }
    let metadata: Metadata = serde_json::from_slice(&metadata.stdout)?;
    let dist = metadata.target_directory.join("dist");
    let output = Command::new(dist.join("workspan"))
        .arg("--version")
        .output()?;
    let actual = String::from_utf8(output.stdout)?;
    if !output.status.success()
        || !actual.starts_with(&format!(
            "workspan {version} (git {},",
            revision.get(..12).ok_or("missing revision")?
        ))
        || !actual.trim_end().ends_with(&format!(", {target})"))
    {
        return Err(format!("binary version, target or source mismatch: {actual}").into());
    }
    let out = tempfile::Builder::new()
        .prefix("release-assets-")
        .tempdir_in(&temp)?;
    let stage = tempfile::tempdir_in(&temp)?;
    let mut entries = Vec::new();
    for package in metadata.packages {
        let bins: Vec<_> = package
            .targets
            .into_iter()
            .filter(|t| t.kind.iter().any(|k| k == "bin"))
            .collect();
        for bin in &bins {
            let app = if bins.len() == 1 {
                package.name.clone()
            } else {
                format!("{}-{}", package.name, bin.name)
            };
            let name = format!("{app}-{target}");
            let archive = format!("{name}.tar.xz");
            let dir = stage.path().join(&name);
            fs::create_dir(&dir)?;
            let src = dist.join(&bin.name);
            executable(&src)?;
            fs::copy(src, dir.join(&bin.name))?;
            let path = out.path().join(&archive);
            if !Command::new("tar")
                .arg("-cJf")
                .arg(&path)
                .arg("-C")
                .arg(stage.path())
                .arg(name)
                .status()?
                .success()
            {
                return Err(format!("failed to package {archive}").into());
            }
            entries.push(format!("{}  ./{archive}\n", sha256(File::open(path)?)?));
        }
    }
    entries.sort();
    let manifest = entries.concat();
    fs::write(
        out.path().join(format!("checksums-{target}.txt")),
        &manifest,
    )?;
    let digest = sha256(manifest.as_bytes())?;
    let archives = verify(out.path(), &target, &digest)?;
    println!(
        "Verified {} archives for {revision}; checksums SHA-256: {digest}",
        archives.len()
    );
    let mut outputs = OpenOptions::new()
        .append(true)
        .create(true)
        .open(env::var_os("GITHUB_OUTPUT").ok_or("missing GITHUB_OUTPUT")?)?;
    writeln!(
        outputs,
        "dir={}\nchecksums_sha256={digest}",
        out.path().display()
    )?;
    let _ = out.keep();
    Ok(())
}

fn executable(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("expected a regular release binary"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(io::Error::other(format!(
                "not executable: {}",
                path.display()
            )));
        }
    }
    Ok(())
}
