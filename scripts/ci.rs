//! Standalone Linux runner helper: compiled before Cargo's target directory exists.
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(test)]
#[path = "ci_tests.rs"]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    if env::var("GITHUB_ACTIONS")? != "true" {
        return Err("this helper runs only in GitHub Actions".into());
    }
    let job_parent = absolute_path("CI_JOB_PARENT")?;
    let temp = job_root(&job_parent)?;
    match env::args().nth(1).as_deref() {
        Some("setup") => {
            let cargo = temp.join("cargo");
            let rustup = temp.join("rustup");
            ensure_directory(&cargo)?;
            ensure_directory(&rustup)?;
            let mut vars = append("GITHUB_ENV")?;
            writeln!(vars, "CARGO_HOME={}", cargo.display())?;
            writeln!(vars, "RUSTUP_HOME={}", rustup.display())?;
            writeln!(append("GITHUB_PATH")?, "{}", cargo.join("bin").display())?;
        }
        Some("cache") => {
            let workspace = absolute_path("GITHUB_WORKSPACE")?;
            if env::current_dir()? != workspace.canonicalize()? {
                return Err("refusing to change target outside the checkout".into());
            }
            cache(&runner_state()?, &workspace, |dir| {
                Ok((
                    mib("du", &["-sm"], dir)?,
                    mib("df", &["-m", "--output=avail"], dir)?,
                ))
            })?;
        }
        Some("isolate") => isolate(&temp, append("GITHUB_ENV")?)?,
        Some("sweep") => {
            let root = env::var_os("BN_E2E_TMPDIR").unwrap_or_default();
            sweep(&temp, Path::new(&root), |mut tmux| {
                // A server can already have exited even though its socket remains.
                tmux.output().map(|_| ())
            })?;
        }
        _ => return Err("expected setup, cache, isolate or sweep".into()),
    }
    Ok(())
}

fn job_root(parent: &Path) -> Result<PathBuf> {
    let root = absolute_path("CI_JOB_ROOT")?;
    validate_job_root(parent, &root)
}

fn validate_job_root(parent: &Path, root: &Path) -> Result<PathBuf> {
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid CI job root")?;
    if root.parent() != Some(parent) || !name.starts_with("workspan-ci-") {
        return Err("refusing CI job root outside job temp".into());
    }
    ensure_directory(root)?;
    let metadata = root.symlink_metadata()?;
    if !metadata.is_dir() || metadata.mode() & 0o777 != 0o700 {
        return Err("refusing linked or non-private CI job root".into());
    }
    Ok(root.to_owned())
}

fn absolute_path(key: &str) -> Result<PathBuf> {
    let value = env::var(key)?;
    let path = PathBuf::from(&value);
    if !path.is_absolute() || path.parent().is_none() || value.contains(['\r', '\n']) {
        return Err(format!("invalid {key}").into());
    }
    Ok(path)
}

fn append(key: &str) -> Result<File> {
    Ok(OpenOptions::new().append(true).open(absolute_path(key)?)?)
}

fn runner_state() -> Result<PathBuf> {
    let runner = env::var("RUNNER_NAME")?;
    if Path::new(&runner).file_name() != Some(runner.as_ref()) || runner.contains(['\r', '\n']) {
        return Err("invalid runner name".into());
    }
    let base = absolute_path("HOME")?.join("ci-rust");
    let state = base.join(runner);
    ensure_directory(&base)?;
    ensure_directory(&state)?;
    Ok(state)
}

fn ensure_directory(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && path.symlink_metadata()?.is_dir() => {
            Ok(())
        }
        Err(e) => Err(format!("cannot use {}: {e}", path.display()).into()),
    }
}

fn mib(tool: &str, args: &[&str], path: &Path) -> Result<i64> {
    let output = Command::new(tool).args(args).arg(path).output()?;
    if !output.status.success() {
        return Err(format!("{tool} failed for {}", path.display()).into());
    }
    Ok(std::str::from_utf8(&output.stdout)?
        .lines()
        .last()
        .and_then(|line| line.split_whitespace().next())
        .ok_or("missing disk usage")?
        .parse()?)
}

fn cache(
    state: &Path,
    workspace: &Path,
    usage: impl FnOnce(&Path) -> Result<(i64, i64)>,
) -> Result<()> {
    let cache = state.join("target");
    ensure_directory(&cache)?;
    let (size, free) = usage(&cache)?;
    println!(
        "build cache: {} ({size} MiB; {free} MiB free)",
        cache.display()
    );
    if size > 50_000 || free < 15_000 {
        fs::remove_dir_all(&cache)?;
        ensure_directory(&cache)?;
    }
    let target = workspace.join("target");
    if target.is_symlink() {
        fs::remove_file(&target)?;
    } else if target.try_exists()? {
        // Checkout cleans the workspace. Never erase an unexpected populated target.
        fs::remove_dir(&target)?;
    }
    symlink(cache, target)?;
    Ok(())
}

fn isolate(temp: &Path, mut vars: impl Write) -> Result<()> {
    let mut nonce = [0; 4];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let root = temp.join(format!("workspan-e2e.{:08x}", u32::from_ne_bytes(nonce)));
    DirBuilder::new().mode(0o700).create(&root)?;
    writeln!(vars, "BN_E2E_TMPDIR={0}\nTMPDIR={0}", root.display())?;
    Ok(())
}

fn sweep(temp: &Path, root: &Path, stop: impl Fn(Command) -> io::Result<()>) -> Result<()> {
    if root.as_os_str().is_empty() {
        return Ok(());
    }
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid E2E temp root")?;
    let recognized = name
        .strip_prefix("workspan-e2e.")
        .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if !recognized || root.as_os_str() != temp.join(name).as_os_str() {
        return Err("refusing E2E temp root outside this job".into());
    }
    let owner = root.symlink_metadata()?;
    if !owner.is_dir() || owner.mode() & 0o777 != 0o700 {
        return Err("refusing linked or non-private E2E root".into());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b"bn-e2e-") {
            continue;
        }
        let dir = entry.path();
        let meta = dir.symlink_metadata()?;
        if meta.is_symlink() || meta.uid() != owner.uid() {
            return Err(format!("refusing linked or foreign sandbox {}", dir.display()).into());
        }
        if !meta.is_dir() {
            continue;
        }
        if let Some(tmux) = sandbox_server(&dir, owner.uid())? {
            stop(tmux)?;
        }
        fs::remove_dir_all(&dir)?;
        println!("swept {}", dir.display());
    }
    Ok(())
}

fn sandbox_server(dir: &Path, uid: u32) -> Result<Option<Command>> {
    let tmux = dir.join("tmux");
    let sockets = tmux.join(format!("tmux-{uid}"));
    let socket = sockets.join("default");
    for path in [&tmux, &sockets, &socket] {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let expected = if path == &socket {
            meta.file_type().is_socket() && meta.nlink() == 1
        } else {
            meta.is_dir()
        };
        if !expected || meta.uid() != uid {
            return Err(format!("refusing unsafe tmux path {}", path.display()).into());
        }
    }
    // TMUX overrides TMUX_TMPDIR. Also pin the exact socket so no fallback
    // can ever select the runner's default server (see bn-e2e/src/proof.rs).
    let mut command = Command::new("tmux");
    command
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env("TMUX_TMPDIR", tmux)
        .arg("-S")
        .arg(socket)
        .arg("kill-server");
    Ok(Some(command))
}
