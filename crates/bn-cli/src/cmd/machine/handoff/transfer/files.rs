//! Keep the destination directory pinned from traversal through publication.
#![allow(
    unsafe_code,
    reason = "Unix descriptor-relative I/O prevents symlink traversal races"
)]
use super::{Result, Stamp};
use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(super) fn validate(path: &str) -> Result<()> {
    if path.contains(['\\', '\0'])
        || path
            .split('/')
            .any(|s| matches!(s, "" | "." | "..") || s.eq_ignore_ascii_case(".git"))
    {
        return Err(io::Error::other(
            "expected a relative workspace file path without .git, . or ..",
        ));
    }
    Ok(())
}

pub(super) struct Location {
    parent: File,
    name: CString,
}

fn open(parent: &File, name: &CStr, flags: i32) -> Result<File> {
    // SAFETY: the borrowed directory and NUL-terminated filename cover the call. A successful
    // open returns one new descriptor, transferred immediately to the File.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

impl Location {
    pub(super) fn local(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("expected a local file"))?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Ok(Self {
            parent: File::open(parent)?,
            name: CString::new(name.as_bytes())?,
        })
    }

    pub(super) fn workspace(root: &Path, path: &str) -> Result<Self> {
        validate(path)?;
        let mut parent = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)?;
        let mut parts = path.split('/');
        let name = CString::new(parts.next_back().unwrap_or_default())?;
        for part in parts {
            parent = open(
                &parent,
                &CString::new(part)?,
                libc::O_RDONLY | libc::O_DIRECTORY,
            )?;
        }
        Ok(Self { parent, name })
    }

    pub(super) fn source(&self) -> Result<File> {
        let file = open(&self.parent, &self.name, libc::O_RDONLY)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("source must be a regular file"));
        }
        Ok(file)
    }

    pub(super) fn check_destination(&self, overwrite: bool) -> Result<()> {
        match self.source() {
            Ok(_) if overwrite => Ok(()),
            Ok(_) => Err(io::Error::other(
                "file exists; confirm replacement with --overwrite",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub(super) fn receive(
        &self,
        input: impl Read,
        stamp: &Stamp,
        overwrite: bool,
    ) -> Result<Staged<'_>> {
        use std::hash::{BuildHasher, RandomState};
        let nonce = RandomState::new().hash_one(std::process::id());
        let name = CString::new(format!(".workspan-handoff-{nonce:016x}.part"))?;
        let mut file = open(
            &self.parent,
            &name,
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
        )?;
        let staged = Staged {
            dest: self,
            name,
            overwrite,
        };
        let bytes = io::copy(&mut input.take(stamp.bytes.saturating_add(1)), &mut file)?;
        file.sync_all()?;
        if bytes != stamp.bytes || Stamp::read(&mut file)? != *stamp {
            return Err(io::Error::other(
                "incomplete or corrupt file; destination unchanged",
            ));
        }
        Ok(staged)
    }
}

pub(super) struct Staged<'a> {
    dest: &'a Location,
    name: CString,
    overwrite: bool,
}

impl Staged<'_> {
    pub(super) fn publish(self) -> Result<()> {
        let dir = self.dest.parent.as_raw_fd();
        let from = self.name.as_ptr();
        let to = self.dest.name.as_ptr();
        self.dest.check_destination(self.overwrite)?;
        // SAFETY: both names are single components borrowing live CStrings. linkat is atomic
        // no-clobber even if a file appears after the check; neither call follows the leaf.
        let status = unsafe {
            if self.overwrite {
                libc::renameat(dir, from, dir, to)
            } else {
                libc::linkat(dir, from, dir, to, 0)
            }
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        // SAFETY: the directory descriptor and CString are still owned by this guard.
        unsafe { libc::unlinkat(self.dest.parent.as_raw_fd(), self.name.as_ptr(), 0) };
    }
}
