use bn_core::flock::{self, FlockOutcome, LockGuard};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub(crate) fn lock(dir: &Path) -> io::Result<LockGuard> {
    let file = flock::open_lock_file(&dir.join(".workspan.lock")).map_err(io::Error::other)?;
    match flock::lock(&file) {
        FlockOutcome::Acquired => Ok(LockGuard::new(file)),
        FlockOutcome::Held => Err(io::Error::other("SSH settings are busy")),
        FlockOutcome::Failed(reason) => Err(io::Error::other(reason)),
    }
}

pub(crate) fn read(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => Ok(String::new()),
        result => result,
    }
}

pub(crate) fn write(path: &Path, text: &str) -> io::Result<bool> {
    if path.exists() && read(path)? == text {
        return Ok(false);
    }
    // Stowed settings can be symlinks. Rename next to the real file without
    // replacing the link or using a predictable temporary filename.
    let path = if path.is_symlink() {
        path.canonicalize()?
    } else {
        PathBuf::from(path)
    };
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing settings directory"))?;
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(true)
}

pub(crate) fn validate_blocks(config: &str, kind: &str) -> io::Result<()> {
    let start = format!("# >>> bn {kind} ");
    let end = format!("# <<< bn {kind} ");
    let mut current = None;
    for line in config.lines().map(str::trim_end) {
        if let Some(name) = line
            .strip_prefix(&start)
            .and_then(|s| s.strip_suffix(" >>>"))
        {
            if current.replace(name).is_some() {
                return Err(io::Error::other("overlapping managed SSH sections"));
            }
        } else if let Some(name) = line.strip_prefix(&end).and_then(|s| s.strip_suffix(" <<<")) {
            if current.take() != Some(name) {
                return Err(io::Error::other("mismatched managed SSH sections"));
            }
        }
    }
    if current.is_some() {
        return Err(io::Error::other("unterminated managed SSH section"));
    }
    Ok(())
}
