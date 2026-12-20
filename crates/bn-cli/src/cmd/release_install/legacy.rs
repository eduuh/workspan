//! Rehearse only in a private mirror. A v1 receipt attests file ownership, not a
//! release version or build identity; never run the legacy bytes or make them a release slot.
use super::{
    assets, current, directory, fingerprint, fs, initialize, io, links, prepare, symlink, Change,
    Error, File, Path, PathBuf, PermissionsExt, Receipt, Result,
};
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use tempfile::TempDir;

mod journal;
use journal::Journal;

#[cfg(test)]
mod tests;

fn real_dir(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    directory(&path)?;
    if path.canonicalize()? != path {
        return Err(Error::other(
            "expected a path without symlinks or parent traversal",
        ));
    }
    Ok(path)
}

fn absent(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(Error::other(format!(
            "refusing occupied path: {}",
            path.display()
        ))),
    }
}

pub(crate) fn rehearse(
    legacy_home: &Path,
    receipt: &Path,
    scratch: &Path,
    source: &Path,
    digest: &str,
    revision: &str,
) -> Result<Change> {
    let home = real_dir(legacy_home)?;
    let run = real_dir(receipt)?;
    let source = real_dir(source)?;
    let scratch = real_dir(scratch)?;
    let store = run
        .parent()
        .ok_or_else(|| Error::other("invalid receipt path"))?;
    if [&home, store, &source]
        .iter()
        .any(|dir| scratch.starts_with(dir))
    {
        return Err(Error::other(
            "scratch directory must be outside all rehearsal inputs",
        ));
    }
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(&scratch)?;
    let full = import(&home, &run, &temp)?;
    let prepared = temp.path().join("prepared");
    fs::create_dir(&prepared)?;
    let (_, next) = prepare(&source, digest, revision, &prepared, full)?;
    round_trip(&temp, &prepared, &next)?;
    temp.close()?;
    Ok(Change::new("rehearsed-rollback", &home, &next, false))
}

fn layout(home: &Path, journal: &Journal<'_>) -> Result<(PathBuf, PathBuf)> {
    let root = home.join(".bn");
    let bin = home.join(".bin");
    let config = home.join(".config/bn");
    let bin_root = journal.field("bin-root")?;
    let config_root = journal.field("config-root")?;
    if Path::new(&journal.field("home-root")?) != root {
        return Err(Error::other("receipt belongs to another legacy home"));
    }
    if Path::new(&bin_root) == bin && Path::new(&config_root) == config {
        absent(&root)?;
        directory(&home.join(".config"))?;
        return Ok((bin, config));
    }
    directory(&root)?;
    absent(&root.join("current"))?;
    absent(&root.join("releases"))?;
    let config = root.join("config");
    if Path::new(&config_root) == config {
        if Path::new(&bin_root) == root.join("bin") {
            return Ok((root.join("bin"), config));
        }
        if Path::new(&bin_root) == bin {
            absent(&root.join("bin"))?;
            return Ok((bin, config));
        }
    }
    Err(Error::other(
        "unrecognized legacy binary/configuration layout",
    ))
}

fn copy_binary(journal: &Journal<'_>, source: &Path, dest: &Path) -> Result<()> {
    let expected = journal.after(source, "binaries")?;
    let mut input = journal.file(source, 0o755)?;
    let mut output = File::create_new(dest)?;
    io::copy(&mut input, &mut output)?;
    if expected != format!("file:755:{}", fingerprint(dest, false)?) {
        return Err(Error::other("legacy binary differs from its receipt"));
    }
    output.set_permissions(fs::Permissions::from_mode(0o755))
}

fn checked_link(journal: &Journal<'_>, path: &Path, component: &str) -> Result<PathBuf> {
    let link = fs::read_link(path)?;
    if !link.is_absolute() || journal.after(path, component)? != format!("link:{}", link.display())
    {
        return Err(Error::other("legacy link differs from its receipt"));
    }
    Ok(link)
}

fn empty_home(path: &Path) -> Result<()> {
    fs::create_dir(path)?;
    fs::create_dir(path.join("bin"))?;
    fs::create_dir(path.join("config"))
}

fn import(home: &Path, run: &Path, temp: &TempDir) -> Result<bool> {
    let journal = Journal::open(run, temp.path().metadata()?.uid())?;
    let (bin, config) = layout(home, &journal)?;
    directory(&bin)?;
    if config.try_exists()? || config.is_symlink() {
        directory(&config)?;
    }
    let components = journal.field("components")?;
    let selected = |name| components.split(',').any(|c| c == name);
    let full = selected("workflow");
    if !selected("binaries") || (full && !selected("links")) {
        return Err(Error::other(
            "expected a core or full legacy binary installation",
        ));
    }
    let mirror = temp.path().join("legacy");
    empty_home(&mirror)?;
    for name in ["workspan", "workspan-mcp"] {
        copy_binary(&journal, &bin.join(name), &mirror.join("bin").join(name))?;
    }
    let anchor = config.join("workspan");
    if selected("links") {
        if checked_link(&journal, &anchor, "links")? != bin.join("workspan") {
            return Err(Error::other(
                "legacy anchor points outside the selected installation",
            ));
        }
        symlink("../bin/workspan", mirror.join("config/workspan"))?;
    } else {
        absent(&anchor)?;
    }
    if full {
        absent(&bin.join("tmux-git"))?;
        let repo = checked_link(&journal, &config.join("repo"), "workflow")?;
        // Preserve the link topology, not a capability to traverse the user's checkout.
        symlink("../shipped", mirror.join("config/repo"))?;
        for name in ["agents", "crons.toml"] {
            if checked_link(&journal, &config.join(name), "links")?
                != repo.join("config").join(name)
            {
                return Err(Error::other("inconsistent legacy catalog links"));
            }
            symlink(
                Path::new("repo/config").join(name),
                mirror.join("config").join(name),
            )?;
        }
    }
    journal.complete()?;
    Ok(full)
}

fn snapshot(root: &Path, full: bool) -> Result<BTreeMap<&'static str, String>> {
    absent(&root.join("current"))?;
    absent(&root.join("releases"))?;
    let mut files = BTreeMap::new();
    for &(name, _) in links(full) {
        let path = root.join(name);
        if path.is_symlink() {
            files.insert(name, format!("link:{}", fs::read_link(path)?.display()));
        } else if path.try_exists()? {
            files.insert(name, fingerprint(&path, true)?);
        }
    }
    Ok(files)
}

fn round_trip(temp: &TempDir, prepared: &Path, next: &Receipt) -> Result<()> {
    let root = temp.path().join("legacy");
    let backup = temp.path().join("backup");
    let managed = temp.path().join("managed");
    let full = !next.catalog.is_empty();
    let before = snapshot(&root, full)?;
    empty_home(&backup)?;
    initialize(&managed, prepared, next)?;
    let paths = || {
        links(full)
            .map(|&(name, _)| name)
            .chain(["releases", "current"])
    };
    for name in paths() {
        if before.contains_key(name) {
            fs::rename(root.join(name), backup.join(name))?;
        }
        fs::rename(managed.join(name), root.join(name))?;
    }
    let (_, active) = current(&root)?;
    if active.manifest_sha256 != next.manifest_sha256 || active.revision != next.revision {
        return Err(Error::other("unexpected active rehearsal release"));
    }
    for name in paths() {
        fs::rename(root.join(name), managed.join(name))?;
        if before.contains_key(name) {
            fs::rename(backup.join(name), root.join(name))?;
        }
    }
    if snapshot(&root, full)? != before {
        return Err(Error::other("legacy rollback verification failed"));
    }
    Ok(())
}
