//! CI-only Cargo example: never included in the release binary set.
use bn_core::release::assets::{catalog_path, core_version, sha256, verify, Catalog};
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
    let actual = core_version(&dist, &revision, &target)?;
    if actual != version {
        return Err(format!("expected release {version}, got {actual}").into());
    }
    let out = tempfile::Builder::new()
        .prefix("release-assets-")
        .tempdir_in(&temp)?;
    let stage = tempfile::tempdir_in(&temp)?;
    let mut entries = Vec::new();
    let catalog = catalog(&revision, &version, &target)?;
    let name = format!("workspan-config-{target}");
    fs::create_dir(stage.path().join(&name))?;
    fs::write(
        stage.path().join(&name).join("config.json"),
        serde_json::to_vec(&catalog)?,
    )?;
    entries.push(archive(stage.path(), out.path(), &name)?);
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
            let dir = stage.path().join(&name);
            fs::create_dir(&dir)?;
            let src = dist.join(&bin.name);
            executable(&src)?;
            fs::copy(src, dir.join(&bin.name))?;
            entries.push(archive(stage.path(), out.path(), &name)?);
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

fn catalog(revision: &str, version: &str, target: &str) -> io::Result<Catalog> {
    // Read the committed blobs, not a runner's potentially modified worktree.
    let git = |args: &[&str]| -> io::Result<String> {
        let output = Command::new("git").args(args).output()?;
        if !output.status.success() {
            return Err(io::Error::other(
                "cannot read the release configuration from Git",
            ));
        }
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let mut catalog = Catalog {
        revision: revision.into(),
        version: version.into(),
        target: target.into(),
        files: Default::default(),
    };
    let paths = git(&[
        "ls-tree",
        "-r",
        "-z",
        "--name-only",
        revision,
        "--",
        "config",
    ])?;
    for path in paths
        .split_terminator('\0')
        .filter(|path| catalog_path(path))
    {
        let mut contents = git(&["show", &format!("{revision}:{path}")])?;
        if path.starts_with("config/workflow/tmux") {
            contents = native_tmux(path, contents)?;
        }
        catalog.files.insert(path.into(), contents);
    }
    for file in [
        "tmux.conf",
        "tmux-modern.conf",
        "tmux-3.8.conf",
        "themes/tokyo-night.conf",
        "themes/tokyo-night-day.conf",
    ] {
        if !catalog
            .files
            .contains_key(&format!("config/workflow/{file}"))
        {
            return Err(io::Error::other(format!(
                "missing release configuration: {file}"
            )));
        }
    }
    catalog.validate(revision, version, target)?;
    Ok(catalog)
}

// A standalone release has no vendor tree. The checkout keeps its opt-in selection
// until the bridge ships; the release must not reference unavailable plugin files.
fn native_tmux(path: &str, mut text: String) -> io::Result<String> {
    if path == "config/workflow/tmux.conf" {
        let (head, selection) = text
            .split_once("# BEGIN checkout recovery selection\n")
            .ok_or_else(|| io::Error::other("missing tmux recovery selection"))?;
        let (_, tail) = selection
            .split_once("# END checkout recovery selection\n")
            .ok_or_else(|| io::Error::other("unterminated tmux recovery selection"))?;
        text = format!("%if \"#{{==:#{{BN_HOME}},}}\"\nBN_HOME=\"$HOME/.bn\"\n%endif\n{head}source-file ~/.config/bn/repo/config/workflow/tmux-native.conf\n{tail}");
    }
    if text.lines().any(|line| {
        !line.trim_start().starts_with('#')
            && (line.contains("/plugins/") || line.contains(".sh\"") || line.contains(".sh'"))
    }) {
        return Err(io::Error::other(format!(
            "legacy tmux dependency in {path}"
        )));
    }
    Ok(text
        .replace("$HOME/.config/bn/", "$BN_HOME/config/")
        .replace("~/.config/bn/", "$BN_HOME/config/"))
}

fn archive(stage: &Path, out: &Path, name: &str) -> io::Result<String> {
    let archive = format!("{name}.tar.xz");
    let path = out.join(&archive);
    if !Command::new("tar")
        .env_remove("TAR_OPTIONS")
        .arg("-cJf")
        .arg(&path)
        .arg("-C")
        .arg(stage)
        .arg(name)
        .status()?
        .success()
    {
        return Err(io::Error::other(format!("failed to package {archive}")));
    }
    Ok(format!("{}  ./{archive}\n", sha256(File::open(path)?)?))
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
