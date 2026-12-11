use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_FILES: usize = 10_000;
const MAX_METADATA: usize = 2 * 1024 * 1024;
const MAX_FILE: usize = 2 * 1024 * 1024;
const MAX_TOTAL: usize = 32 * 1024 * 1024;
const CAPTURE_BUDGET: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFingerprint {
    pub version: u32,
    pub policy: String,
    pub head: String,
    pub digest: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkspaceObservation {
    Complete {
        fingerprint: WorkspaceFingerprint,
    },
    Incomplete {
        reason: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBinding {
    pub before: WorkspaceObservation,
    pub after: WorkspaceObservation,
}

impl WorkspaceBinding {
    pub fn stable(&self) -> Option<&WorkspaceFingerprint> {
        match (&self.before, &self.after) {
            (
                WorkspaceObservation::Complete {
                    fingerprint: before,
                },
                WorkspaceObservation::Complete { fingerprint: after },
            ) if before.version == 1 && before == after => Some(before),
            _ => None,
        }
    }
}

pub fn inputs<'a>(cfg: &'a crate::resolver::Config, repo: &str) -> Option<&'a [String]> {
    let base = repo.rsplit('/').next().unwrap_or(repo);
    [repo, base]
        .into_iter()
        .find_map(|name| {
            cfg.repos
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, config)| config)
        })
        .and_then(|config| config.proof_inputs.as_deref())
}

pub fn capture(root: &Path, inputs: &[String]) -> WorkspaceObservation {
    match observe(root, inputs) {
        Ok(fingerprint) => WorkspaceObservation::Complete { fingerprint },
        Err(reason) => WorkspaceObservation::Incomplete {
            reason: reason.into(),
        },
    }
}

fn observe(root: &Path, inputs: &[String]) -> Result<WorkspaceFingerprint, &'static str> {
    let deadline = Instant::now() + CAPTURE_BUDGET;
    if inputs.is_empty()
        || inputs.len() > MAX_FILES
        || inputs.iter().map(String::len).sum::<usize>() > MAX_METADATA
    {
        return Err("invalid_policy");
    }
    let paths: BTreeSet<_> = inputs.iter().map(String::as_str).collect();
    if paths.iter().any(|path| !safe_path(path)) {
        return Err("unsafe_policy");
    }
    let root = root.canonicalize().map_err(|_| "unavailable_root")?;
    let git_root = git(&root, &["rev-parse", "--show-toplevel"], deadline)?;
    if Path::new(
        std::str::from_utf8(&git_root)
            .map_err(|_| "invalid_root")?
            .trim(),
    ) != root
    {
        return Err("wrong_root");
    }
    let head = git(&root, &["rev-parse", "--verify", "HEAD"], deadline)?;
    let index = git(&root, &["ls-files", "--stage", "-z"], deadline)?;
    let entries: Vec<_> = index.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
    if entries.len() > MAX_FILES {
        return Err("file_limit");
    }
    for entry in &entries {
        let entry = std::str::from_utf8(entry).map_err(|_| "unsupported_path")?;
        let (mode, rest) = entry.split_once(' ').ok_or("invalid_index")?;
        let (_, path) = rest.split_once('\t').ok_or("invalid_index")?;
        if !matches!(mode, "100644" | "100755") || !rest.ends_with(&format!(" 0\t{path}")) {
            return Err("unsupported_index");
        }
        // An omitted tracked input cannot silently become an unobserved dependency.
        if !paths.contains(path) {
            return Err("unapproved_input");
        }
    }
    if !git(
        &root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        deadline,
    )?
    .is_empty()
    {
        return Err("untracked_input");
    }
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    feed(&mut digest, &index);
    let mut policy = ring::digest::Context::new(&ring::digest::SHA256);
    let mut total = 0;
    let mut dirty = !git(
        &root,
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-ext-diff",
            "--no-renames",
            "-z",
            "HEAD",
        ],
        deadline,
    )?
    .is_empty();
    let mut observed = Vec::new();
    for path in paths {
        if Instant::now() >= deadline {
            return Err("time_limit");
        }
        feed(&mut policy, path.as_bytes());
        feed(&mut digest, path.as_bytes());
        match open_input(&root, path) {
            Ok(file) => {
                let before = file.metadata().map_err(|_| "unreadable_input")?;
                if !before.is_file()
                    || before.len() > MAX_FILE as u64
                    || total + before.len() as usize > MAX_TOTAL
                {
                    return Err("unsupported_input");
                }
                let mut cat = Command::new("cat");
                cat.stdin(file.try_clone().map_err(|_| "unreadable_input")?);
                let bytes = bounded(&mut cat, MAX_FILE, deadline)?;
                total += bytes.len();
                if total > MAX_TOTAL {
                    return Err("byte_limit");
                }
                let after = open_input(&root, path)
                    .and_then(|file| file.metadata())
                    .map_err(|_| "input_changed")?;
                if !same_metadata(&before, &after) {
                    return Err("input_changed");
                }
                observed.push((path, after.clone()));
                feed(&mut digest, b"file");
                feed(&mut digest, &mode(&after).to_le_bytes());
                feed(&mut digest, &bytes);
                // This SHA-1/SHA-256 object comparison reads approved bytes only.
                let indexed = entries.iter().find_map(|entry| {
                    let text = std::str::from_utf8(entry).ok()?;
                    let (metadata, name) = text.split_once('\t')?;
                    (name == path).then_some(metadata)
                });
                dirty |= indexed.is_none_or(|metadata| {
                    let oid = metadata.split_whitespace().nth(1).unwrap_or_default();
                    let algorithm = match oid.len() {
                        40 => &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
                        _ => &ring::digest::SHA256,
                    };
                    let mut blob = ring::digest::Context::new(algorithm);
                    blob.update(format!("blob {}\0", bytes.len()).as_bytes());
                    blob.update(&bytes);
                    hex(blob.finish().as_ref()) != oid
                        || metadata.starts_with("100755") != (mode(&after) & 0o111 != 0)
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                feed(&mut digest, b"missing");
                dirty = true;
            }
            Err(_) => return Err("unsafe_input"),
        }
    }
    for (path, metadata) in observed {
        if Instant::now() >= deadline {
            return Err("time_limit");
        }
        let current = open_input(&root, path)
            .and_then(|file| file.metadata())
            .map_err(|_| "input_changed")?;
        if !same_metadata(&metadata, &current) {
            return Err("input_changed");
        }
    }
    if git(&root, &["rev-parse", "--verify", "HEAD"], deadline)? != head
        || git(&root, &["ls-files", "--stage", "-z"], deadline)? != index
        || !git(
            &root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            deadline,
        )?
        .is_empty()
    {
        return Err("repository_changed");
    }
    Ok(WorkspaceFingerprint {
        version: 1,
        policy: hex(policy.finish().as_ref()),
        head: String::from_utf8(head)
            .map_err(|_| "invalid_head")?
            .trim()
            .into(),
        digest: hex(digest.finish().as_ref()),
        dirty,
    })
}

fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.contains(['\0', '\n', '\r', '\\'])
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !path.split('/').any(|part| {
            let part = part.to_ascii_lowercase();
            part == ".git"
                || part == ".env"
                || part.starts_with(".env.")
                || matches!(part.as_str(), "secrets" | "credentials" | ".ssh" | ".aws")
                || part.ends_with(".pem")
                || part.ends_with(".key")
        })
}

fn feed(context: &mut ring::digest::Context, bytes: &[u8]) {
    context.update(&(bytes.len() as u64).to_le_bytes());
    context.update(bytes);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn git(root: &Path, args: &[&str], deadline: Instant) -> Result<Vec<u8>, &'static str> {
    let mut command = Command::new("git");
    command
        .arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0");
    bounded(&mut command, MAX_METADATA, deadline)
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "Nonblocking pipe setup uses fcntl on an owned live descriptor"
)]
fn bounded(
    command: &mut Command,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>, &'static str> {
    use std::os::fd::AsRawFd;
    if Instant::now() >= deadline {
        return Err("time_limit");
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "helper_failed")?;
    let result = (|| {
        let mut pipe = child.stdout.take().ok_or("helper_failed")?;
        // Nonblocking pipes keep metadata enumeration and approved-file reads within one budget.
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
            return Err("helper_failed");
        }
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            if Instant::now() >= deadline {
                return Err("time_limit");
            }
            match pipe.read(&mut chunk) {
                Ok(0) => {
                    if let Some(status) = child.try_wait().map_err(|_| "helper_failed")? {
                        return status.success().then_some(bytes).ok_or("helper_failed");
                    }
                }
                Ok(count) => {
                    if bytes.len() + count > limit {
                        return Err("output_limit");
                    }
                    bytes.extend_from_slice(&chunk[..count]);
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return Err("helper_failed"),
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

#[cfg(not(unix))]
fn bounded(_: &mut Command, _: usize, _: Instant) -> Result<Vec<u8>, &'static str> {
    Err("unsupported_platform")
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "Descriptor-relative O_NOFOLLOW opens prevent symlink traversal races"
)]
fn open_input(root: &Path, path: &str) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let mut directory = std::fs::File::open(root)?;
    local_file(&directory)?;
    let parts: Vec<_> = path.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        let name = std::ffi::CString::new(*part)?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if index + 1 == parts.len() {
                0
            } else {
                libc::O_DIRECTORY
            };
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        directory = unsafe { std::fs::File::from_raw_fd(fd) };
        local_file(&directory)?;
    }

    #[cfg(target_os = "linux")]
    fn local_file(file: &std::fs::File) -> std::io::Result<()> {
        use std::os::fd::AsRawFd;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        if unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let kind = unsafe { stat.assume_init() }.f_type as u64;
        // Network/FUSE/device-backed special mounts cannot promise bounded open/metadata operations.
        if matches!(
            kind,
            0xef53 | 0x58465342 | 0x9123683e | 0x01021994 | 0x794c7630
        ) {
            Ok(())
        } else {
            Err(std::io::Error::other("unsupported filesystem"))
        }
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    fn local_file(_: &std::fs::File) -> std::io::Result<()> {
        Err(std::io::Error::other("unsupported filesystem"))
    }
    Ok(directory)
}

#[cfg(not(unix))]
fn open_input(_: &Path, _: &str) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::other("unsupported platform"))
}

#[cfg(unix)]
fn mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    metadata.mode() & 0o777
}

#[cfg(not(unix))]
fn mode(_: &std::fs::Metadata) -> u32 {
    0
}

fn same_metadata(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            before.dev(),
            before.ino(),
            before.ctime(),
            before.ctime_nsec(),
            before.mtime(),
            before.mtime_nsec(),
            before.len(),
            before.mode(),
        ) == (
            after.dev(),
            after.ino(),
            after.ctime(),
            after.ctime_nsec(),
            after.mtime(),
            after.mtime_nsec(),
            after.len(),
            after.mode(),
        )
    }
    #[cfg(not(unix))]
    {
        before.len() == after.len() && before.modified().ok() == after.modified().ok()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn repository() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "test"],
            vec!["config", "user.email", "test@example.invalid"],
        ] {
            assert!(Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success());
        }
        std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        assert!(Command::new("git")
            .args(["add", "main.rs"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["commit", "-qm", "seed"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        temp
    }

    #[test]
    fn dirty_contents_bind_evidence_without_moving_head() {
        let temp = repository();
        let inputs = vec!["main.rs".into()];
        std::fs::write(temp.path().join("main.rs"), "first dirty\n").unwrap();
        let before = capture(temp.path(), &inputs);
        let stable = WorkspaceBinding {
            before: before.clone(),
            after: capture(temp.path(), &inputs),
        };
        assert!(stable.stable().unwrap().dirty);
        std::fs::write(temp.path().join("main.rs"), "other dirty\n").unwrap();
        let changed = WorkspaceBinding {
            before,
            after: capture(temp.path(), &inputs),
        };
        assert!(changed.stable().is_none());
    }

    #[test]
    fn unsafe_or_uncovered_inputs_and_limits_fail_closed() {
        let temp = repository();
        for inputs in [
            vec![".env".into()],
            vec!["../main.rs".into()],
            vec!["other.rs".into()],
        ] {
            assert!(matches!(
                capture(temp.path(), &inputs),
                WorkspaceObservation::Incomplete { .. }
            ));
        }
        std::fs::write(temp.path().join("main.rs"), vec![b'x'; MAX_FILE + 1]).unwrap();
        assert!(matches!(
            capture(temp.path(), &["main.rs".into()]),
            WorkspaceObservation::Incomplete { .. }
        ));
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "while :; do printf xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; done",
        ]);
        assert_eq!(
            bounded(&mut command, 32, Instant::now() + Duration::from_secs(1)),
            Err("output_limit")
        );
        let mut command = Command::new("sleep");
        command.arg("1");
        assert_eq!(
            bounded(&mut command, 32, Instant::now() + Duration::from_millis(10)),
            Err("time_limit")
        );
        std::fs::remove_file(temp.path().join("main.rs")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(
            outside.path().join("not-an-input"),
            "synthetic excluded data",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("not-an-input"),
            temp.path().join("main.rs"),
        )
        .unwrap();
        assert_eq!(
            capture(temp.path(), &["main.rs".into()]),
            WorkspaceObservation::Incomplete {
                reason: "unsafe_input".into()
            }
        );
    }
}
