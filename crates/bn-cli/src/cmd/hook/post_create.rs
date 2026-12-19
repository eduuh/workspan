//! Opt-in equivalent of config/hooks/post-create. Dispatch still runs the user's hooks.

use std::fs::File;
use std::io::{self, Error, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(super) fn run() -> io::Result<()> {
    let main = hook_path("BN_MAIN_PATH")?;
    let worktree = hook_path("BN_WORKTREE_PATH")?.canonicalize()?;
    if std::env::current_dir()?.canonicalize()? != worktree {
        return Err(Error::other("not running in BN_WORKTREE_PATH"));
    }
    copy_missing(&main, &worktree)
}

fn hook_path(key: &str) -> io::Result<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Error::other(format!("{key} is not set")))
}

fn copy_missing(main: &Path, worktree: &Path) -> io::Result<()> {
    for name in [".env", ".env.local"] {
        let source = main.join(name);
        let dest = worktree.join(name);
        if dest.is_symlink() || dest.try_exists()? {
            continue;
        }
        let mut source = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(source)
        {
            Ok(file) if file.metadata()?.is_file() => file,
            Ok(_) => continue,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) if err.raw_os_error() == Some(libc::ELOOP) => continue,
            Err(err) => return Err(err),
        };
        // Publish a complete, private file without ever replacing a concurrent user edit.
        let mut staged = tempfile::NamedTempFile::new_in(worktree)?;
        io::copy(&mut source, &mut staged)?;
        match staged.persist_noclobber(&dest) {
            Ok(_) => println!("  copied {name}"),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn copies_only_missing_files_and_never_writes_through_a_dangling_link() {
        let main = tempfile::tempdir().unwrap();
        let worktree = tempfile::tempdir().unwrap();
        fs::write(main.path().join(".env"), "shared").unwrap();
        fs::write(main.path().join(".env.local"), "local").unwrap();
        let outside = main.path().join("missing");
        std::os::unix::fs::symlink(&outside, worktree.path().join(".env.local")).unwrap();

        copy_missing(main.path(), worktree.path()).unwrap();
        assert_eq!(fs::read(worktree.path().join(".env")).unwrap(), b"shared");
        assert!(!outside.exists());
        assert!(worktree.path().join(".env.local").is_symlink());
        fs::write(worktree.path().join(".env"), "personal").unwrap();
        copy_missing(main.path(), worktree.path()).unwrap();
        assert_eq!(fs::read(worktree.path().join(".env")).unwrap(), b"personal");
    }
}
