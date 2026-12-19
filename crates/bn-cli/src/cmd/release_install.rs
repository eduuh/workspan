//! A single relative pointer switches both binaries and the catalog. Older releases
//! stay intact; neither activation nor rollback writes through user-owned links.
use super::release_stage::{prepare, Receipt, TARGET};
use bn_core::flock::{self, FlockOutcome, LockGuard};
use bn_core::release::{assets, SemVer};
use std::fs::{self, File};
use std::io::{self, Error, Result};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};

mod legacy;
pub(crate) use legacy::rehearse;

const CORE: &[(&str, &str)] = &[
    ("bin/workspan", "../current/workspan"),
    ("bin/workspan-mcp", "../current/workspan-mcp"),
    ("config/workspan", "../bin/workspan"),
];
const FULL: &[(&str, &str)] = &[
    ("bin/tmux-git", "../current/tmux-git"),
    ("config/repo", "../current/repo"),
    ("config/agents", "repo/config/agents"),
    ("config/crons.toml", "repo/config/crons.toml"),
];

fn links(full: bool) -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    CORE.iter().chain(if full { FULL } else { &[] })
}

fn lock(root: &Path) -> Result<LockGuard> {
    let file = File::open(root)?;
    match flock::try_lock(&file) {
        FlockOutcome::Acquired => Ok(LockGuard::new(file)),
        FlockOutcome::Held => Err(Error::other("another release change is in progress")),
        FlockOutcome::Failed(reason) => Err(Error::other(reason)),
    }
}

fn directory(path: &Path) -> Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(Error::other(format!(
            "expected a real directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn fingerprint(path: &Path, executable: bool) -> Result<String> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || (executable && meta.permissions().mode() & 0o111 == 0) {
        return Err(Error::other(format!(
            "not a release file: {}",
            path.display()
        )));
    }
    assets::sha256(File::open(path)?)
}

fn slot(root: &Path, id: &str) -> Result<PathBuf> {
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::other("invalid release slot"));
    }
    Ok(root.join("releases").join(id))
}

fn read_slot(root: &Path, id: &str) -> Result<Receipt> {
    let path = slot(root, id)?;
    directory(&path)?;
    let file = path.join("receipt.json");
    if !file.symlink_metadata()?.is_file() {
        return Err(Error::other("missing release receipt"));
    }
    let bytes = fs::read(file)?;
    if assets::sha256(&bytes[..])? != id {
        return Err(Error::other("release receipt changed"));
    }
    let receipt: Receipt = serde_json::from_slice(&bytes)?;
    let full = !receipt.catalog.is_empty();
    if receipt.target != TARGET || receipt.binaries.len() != if full { 3 } else { 2 } {
        return Err(Error::other("incompatible release receipt"));
    }
    for bin in ["workspan", "workspan-mcp"]
        .into_iter()
        .chain(full.then_some("tmux-git"))
    {
        if receipt.binaries.get(bin) != Some(&fingerprint(&path.join(bin), true)?) {
            return Err(Error::other(format!("{bin} changed since installation")));
        }
    }
    for (name, expected) in &receipt.catalog {
        if !assets::catalog_path(name) {
            return Err(Error::other("invalid catalog path"));
        }
        let mut file = path.join("repo");
        for part in name.split('/') {
            directory(&file)?;
            file.push(part);
        }
        if fingerprint(&file, false)? != *expected {
            return Err(Error::other(format!("installed catalog changed: {name}")));
        }
    }
    Ok(receipt)
}

fn current(root: &Path) -> Result<(String, Receipt)> {
    for name in ["bin", "config", "releases"] {
        directory(&root.join(name))?;
    }
    let link = fs::read_link(root.join("current"))?;
    let id = link
        .to_str()
        .and_then(|s| s.strip_prefix("releases/"))
        .ok_or_else(|| Error::other("unrecognized active release"))?;
    let receipt = read_slot(root, id)?;
    for (name, target) in links(!receipt.catalog.is_empty()) {
        if fs::read_link(root.join(name))? != Path::new(target) {
            return Err(Error::other(format!("managed link changed: {name}")));
        }
    }
    Ok((id.into(), receipt))
}

fn rank(version: &str) -> Result<(u64, u64, u64)> {
    let v = SemVer::parse(version)
        .filter(|v| v.to_tag() == format!("v{version}"))
        .ok_or_else(|| Error::other("invalid release version"))?;
    Ok((v.major, v.minor, v.patch))
}

fn switch(root: &Path, id: &str) -> Result<()> {
    let tmp = tempfile::tempdir_in(root)?;
    let pointer = tmp.path().join("current");
    symlink(Path::new("releases").join(id), &pointer)?;
    fs::rename(pointer, root.join("current"))
}

fn publish(root: &Path, prepared: &Path, receipt: &Receipt) -> Result<()> {
    let bytes = serde_json::to_vec(receipt)?;
    let id = assets::sha256(&bytes[..])?;
    let destination = slot(root, &id)?;
    if destination.try_exists()? || destination.is_symlink() {
        // A rollback or interruption may have left this exact slot in place.
        read_slot(root, &id)?;
    } else {
        fs::write(prepared.join("receipt.json"), bytes)?;
        fs::rename(prepared, destination)?;
    }
    switch(root, &id)
}

fn initialize(root: &Path, prepared: &Path, receipt: &Receipt) -> Result<()> {
    let tmp = tempfile::tempdir_in(
        root.parent()
            .ok_or_else(|| Error::other("invalid install root"))?,
    )?;
    for name in ["bin", "config", "releases"] {
        fs::create_dir(tmp.path().join(name))?;
    }
    for (name, target) in links(!receipt.catalog.is_empty()) {
        symlink(target, tmp.path().join(name))?;
    }
    publish(tmp.path(), prepared, receipt)?;
    fs::create_dir(root)?;
    if let Err(e) = fs::rename(tmp.path(), root) {
        let _ = fs::remove_dir(root);
        return Err(e);
    }
    let _ = tmp.keep();
    Ok(())
}

#[derive(serde::Serialize)]
pub(crate) struct Change {
    action: &'static str,
    root: PathBuf,
    version: String,
    revision: String,
    full: bool,
    applied: bool,
}

impl Change {
    fn new(action: &'static str, root: &Path, receipt: &Receipt, applied: bool) -> Self {
        Self {
            action,
            root: root.into(),
            version: receipt.version.clone(),
            revision: receipt.revision.clone(),
            full: !receipt.catalog.is_empty(),
            applied,
        }
    }
}

pub(crate) fn install(
    root: &Path,
    source: &Path,
    digest: &str,
    revision: &str,
    full: bool,
    apply: bool,
) -> Result<Change> {
    let root = std::path::absolute(root)?;
    if root.is_symlink() {
        return Err(Error::other("install root cannot be a symlink"));
    }
    let existing = root.try_exists()?;
    if existing {
        directory(&root)?;
        if !root.join("current").is_symlink() {
            return Err(Error::other(
                "existing unmanaged home; use a new directory or the approved upgrade bridge",
            ));
        }
    }
    let parent = root
        .parent()
        .ok_or_else(|| Error::other("invalid install root"))?;
    let prepared = if apply {
        tempfile::tempdir_in(if existing { &root } else { parent })?
    } else {
        tempfile::tempdir()?
    };
    let (_, mut next) = prepare(source, digest, revision, prepared.path(), full)?;
    if !existing {
        if apply {
            initialize(&root, prepared.path(), &next)?;
        }
        return Ok(Change::new("install", &root, &next, apply));
    }
    let _guard = lock(&root)?;
    let (id, old) = current(&root)?;
    if old.catalog.is_empty() != next.catalog.is_empty() {
        return Err(Error::other(
            "upgrade must preserve the installed core/full mode",
        ));
    }
    if old.manifest_sha256 == digest && old.revision == revision {
        return Ok(Change::new("unchanged", &root, &old, false));
    }
    if rank(&next.version)? <= rank(&old.version)? {
        return Err(Error::other(
            "refusing a downgrade or a different build of the same version",
        ));
    }
    super::self_update_check::check_candidate(&prepared.path().join("workspan"))?;
    next.previous = Some(id);
    if apply {
        publish(&root, prepared.path(), &next)?;
    }
    Ok(Change::new("upgrade", &root, &next, apply))
}

pub(crate) fn rollback(root: &Path, digest: &str, apply: bool) -> Result<Change> {
    let root = std::path::absolute(root)?;
    directory(&root)?;
    let _guard = lock(&root)?;
    let (_, active) = current(&root)?;
    if active.manifest_sha256 != digest {
        return Err(Error::other(
            "active release does not match the requested rollback",
        ));
    }
    let id = active
        .previous
        .as_deref()
        .ok_or_else(|| Error::other("no previous release"))?;
    let previous = read_slot(&root, id)?;
    if previous.catalog.is_empty() != active.catalog.is_empty() {
        return Err(Error::other("incompatible rollback mode"));
    }
    super::self_update_check::check_candidate(&slot(&root, id)?.join("workspan"))?;
    if apply {
        switch(&root, id)?;
    }
    Ok(Change::new("rollback", &root, &previous, apply))
}

pub(super) fn update_managed(root: &Path) -> Result<String> {
    let Some(source) = std::env::var_os("BN_UPDATE_DIR") else {
        current(root)?;
        return Ok("no pinned offline release; use workspan setup install-release".into());
    };
    let pin = |name| std::env::var(name).map_err(|_| Error::other(format!("missing {name}")));
    upgrade(
        root,
        Path::new(&source),
        &pin("BN_UPDATE_MANIFEST_SHA256")?,
        &pin("BN_UPDATE_REVISION")?,
        true,
    )
}

pub(super) fn upgrade(
    root: &Path,
    source: &Path,
    digest: &str,
    revision: &str,
    apply: bool,
) -> Result<String> {
    directory(root)?;
    let (_, receipt) = current(root)?;
    let change = install(
        root,
        source,
        digest,
        revision,
        !receipt.catalog.is_empty(),
        apply,
    )?;
    Ok(format!(
        "{}{} {} ({})",
        if apply { "" } else { "preview: " },
        change.action,
        change.version,
        change.revision
    ))
}

pub(crate) fn report(command: &str, result: io::Result<Change>, json: bool) {
    let change =
        result.unwrap_or_else(|e| crate::fail_json(json, command, "release", &e.to_string()));
    if json {
        crate::json_ok(command, serde_json::json!(change));
    } else {
        let prefix = if change.applied { "applied" } else { "preview" };
        println!(
            "{prefix}: {} {} ({}) at {}",
            change.action,
            change.version,
            change.revision,
            change.root.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bn_core::test_support::{env_lock, EnvGuard};

    #[test]
    fn rollback_is_pinned_to_the_active_release_and_protects_changes() {
        let _guard = env_lock();
        let temp = tempfile::tempdir_in(".").unwrap();
        let _home = EnvGuard::set("HOME", temp.path());
        let _config = EnvGuard::set("XDG_CONFIG_HOME", temp.path());
        let root = temp.path().join("home");
        let fixture = |version: &str| -> Result<_> {
            let dir = tempfile::tempdir_in(temp.path())?;
            let mut binaries = std::collections::BTreeMap::new();
            for name in ["workspan", "workspan-mcp"] {
                let path = dir.path().join(name);
                fs::write(&path, format!("{name} {version}"))?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
                binaries.insert(name.into(), fingerprint(&path, true)?);
            }
            Ok((
                dir,
                Receipt {
                    target: TARGET.into(),
                    version: version.into(),
                    revision: "a".repeat(40),
                    manifest_sha256: assets::sha256(version.as_bytes())?,
                    binaries,
                    catalog: Default::default(),
                    previous: None,
                },
            ))
        };
        let (first, old) = fixture("1.0.0").unwrap();
        initialize(&root, first.path(), &old).unwrap();
        fs::write(root.join("config/personal"), "mine").unwrap();
        let (next, mut new) = fixture("1.1.0").unwrap();
        new.previous = Some(current(&root).unwrap().0);
        publish(&root, next.path(), &new).unwrap();
        assert!(rollback(&root, &old.manifest_sha256, true).is_err());
        assert_eq!(
            fs::read_to_string(root.join("config/workspan")).unwrap(),
            "workspan 1.1.0"
        );
        rollback(&root, &new.manifest_sha256, true).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("bin/workspan-mcp")).unwrap(),
            "workspan-mcp 1.0.0"
        );
        assert_eq!(
            fs::read_to_string(root.join("config/personal")).unwrap(),
            "mine"
        );
        fs::write(root.join("bin/workspan"), "local edit").unwrap();
        assert!(current(&root).is_err());
    }
}
