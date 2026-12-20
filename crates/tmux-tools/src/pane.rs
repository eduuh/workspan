use anyhow::{ensure, Context, Result};
use std::fs::{self, DirBuilder};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tmux_kit::tmux_try;

pub fn option(name: &str) -> Result<String> {
    Ok(tmux_try(&["show-options", "-gqv", name])?
        .trim_end_matches('\n')
        .into())
}

pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("expected an absolute HOME")
}

pub fn private_dir(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "expected an absolute state directory");
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "{} must be a private directory (0700)",
        path.display()
    );
    Ok(())
}

pub fn validate(id: &str) -> Result<()> {
    ensure!(
        id.strip_prefix('%')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        "invalid pane ID"
    );
    Ok(())
}

pub fn capture(id: &str, history: bool) -> Result<String> {
    validate(id)?;
    let start = if history { "-" } else { "0" };
    let text = tmux_try(&["capture-pane", "-pJ", "-S", start, "-t", id])?;
    Ok(text.trim_end_matches('\n').into())
}
