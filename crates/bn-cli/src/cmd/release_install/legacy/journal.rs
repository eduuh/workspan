//! Read-only subset of the v1 install journal. Target paths always come from the layout,
//! never from the journal; an operation must still hold its per-target ownership claim.
use super::{absent, assets, Error, File, Path, Result};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

pub(super) struct Journal<'a> {
    run: &'a Path,
    store: &'a Path,
    id: &'a str,
    uid: u32,
}

impl<'a> Journal<'a> {
    pub(super) fn open(run: &'a Path, uid: u32) -> Result<Self> {
        let id = run
            .file_name()
            .and_then(|id| id.to_str())
            .unwrap_or_default();
        let store = run
            .parent()
            .ok_or_else(|| Error::other("missing installation store"))?;
        if !id.strip_prefix("run.").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        }) || store.file_name().is_none_or(|name| name != "installations")
        {
            return Err(Error::other(
                "expected an explicit installations/run.* receipt",
            ));
        }
        let journal = Self {
            run,
            store,
            id,
            uid,
        };
        for path in [store, run, &store.join("owners"), &run.join("operations")] {
            journal.private_dir(path)?;
        }
        journal.complete()?;
        Ok(journal)
    }

    fn private_dir(&self, path: &Path) -> Result<()> {
        let meta = path.symlink_metadata()?;
        if !meta.is_dir() || meta.uid() != self.uid || meta.mode() & 0o7777 != 0o700 {
            return Err(Error::other(
                "legacy receipt directory must be private and owned by this user",
            ));
        }
        Ok(())
    }

    pub(super) fn file(&self, path: &Path, mode: u32) -> Result<File> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != self.uid
            || meta.mode() & 0o7777 != mode
            || meta.nlink() != 1
        {
            return Err(Error::other(format!(
                "unexpected legacy file: {}",
                path.display()
            )));
        }
        Ok(file)
    }

    fn read(&self, path: &Path) -> Result<String> {
        let mut text = String::new();
        self.file(path, 0o600)?
            .take(16385)
            .read_to_string(&mut text)?;
        if text.len() > 16384 {
            return Err(Error::other("oversized legacy receipt field"));
        }
        if text.ends_with('\n') {
            text.pop();
        }
        Ok(text)
    }

    pub(super) fn field(&self, name: &str) -> Result<String> {
        self.read(&self.run.join(name))
    }

    pub(super) fn complete(&self) -> Result<()> {
        absent(&self.store.join("lock"))?;
        absent(&self.store.join("recovery"))?;
        if self.field("version")? != "1" || self.field("status")? != "complete" {
            return Err(Error::other("expected a complete version 1 legacy receipt"));
        }
        Ok(())
    }

    pub(super) fn after(&self, target: &Path, component: &str) -> Result<String> {
        let key = assets::sha256(target.as_os_str().as_encoded_bytes())?;
        let claim = self.read(&self.store.join("owners").join(key))?;
        let index = claim
            .split_once('/')
            .filter(|(id, entry)| {
                *id == self.id && entry.len() == 8 && entry.bytes().all(|b| b.is_ascii_digit())
            })
            .ok_or_else(|| Error::other("legacy target not owned by this receipt"))?
            .1;
        let op = self.run.join("operations").join(index);
        self.private_dir(&op)?;
        let field = |name: &str| self.read(&op.join(name));
        if field("status")? != "applied"
            || field("component")? != component
            || Path::new(&field("target")?) != target
            || Some(Path::new(&field("parent")?)) != target.parent()
        {
            return Err(Error::other("mismatched legacy installation operation"));
        }
        field("after")
    }
}
