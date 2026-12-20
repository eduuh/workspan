use super::{error, Error, Request, Result, Row, Spec};
use bn_core::flock::{self, FlockOutcome, LockGuard};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn private(dir: PathBuf) -> Result<PathBuf> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let meta = dir.symlink_metadata()?;
    let home = dirs::home_dir().ok_or_else(|| error("storage", "missing home directory"))?;
    if !meta.is_dir() || meta.uid() != home.metadata()?.uid() || meta.mode() & 0o077 != 0 {
        return Err(error(
            "storage",
            format!("expected a private directory: {}", dir.display()),
        ));
    }
    Ok(dir)
}

pub(super) fn runtime() -> Result<PathBuf> {
    let dir = dirs::cache_dir()
        .ok_or_else(|| error("storage", "missing local cache"))?
        .join("bn/ports");
    // Leave room for OpenSSH's temporary suffix as it publishes the master socket.
    if dir.as_os_str().len() > 70 {
        let key = bn_core::hash::fnv1a64(dir.as_os_str().as_encoded_bytes());
        return private(PathBuf::from(format!("/tmp/ws-ports-{key:016x}")));
    }
    private(dir)
}

pub(super) fn lock(path: &Path, wait: bool) -> Result<LockGuard> {
    let file = flock::open_lock_file(path).map_err(|e| error("lock", e))?;
    let outcome = if wait {
        flock::lock(&file)
    } else {
        flock::try_lock(&file)
    };
    match outcome {
        FlockOutcome::Acquired => Ok(LockGuard::new(file)),
        FlockOutcome::Held => Err(error("owner_busy", "another owner is active")),
        FlockOutcome::Failed(e) => Err(error("lock", e)),
    }
}

fn pin_file() -> Result<PathBuf> {
    Ok(private(bn_core::resolver::config_dir().join("ports"))?.join("pins.json"))
}

pub(super) fn pins() -> Result<BTreeMap<String, Spec>> {
    match fs::read(pin_file()?) {
        Ok(bytes) => {
            let pins: BTreeMap<String, Spec> = serde_json::from_slice(&bytes)?;
            for (id, spec) in &pins {
                spec.validate()?;
                if id != &spec.id() || spec.reverse || !crate::cmd::agent::safe_ssh_host(&spec.host)
                {
                    return Err(error("invalid_pin", "invalid saved forward"));
                }
            }
            Ok(pins)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn set_pin(id: &str, spec: Option<Spec>) -> Result<Option<Spec>> {
    let path = pin_file()?;
    let _guard = lock(&path.with_extension("lock"), true)?;
    let mut pins = pins()?;
    let previous = match spec {
        Some(spec) => pins.insert(id.into(), spec),
        None => pins.remove(id),
    };
    bn_core::fs::write_atomic(&path, &serde_json::to_vec(&pins)?)?;
    Ok(previous)
}

pub(super) fn socket(host: &str) -> Result<PathBuf> {
    if !crate::cmd::agent::safe_ssh_host(host) {
        return Err(error("invalid_host", "invalid host alias"));
    }
    Ok(runtime()?.join(format!(
        "{:016x}.sock",
        bn_core::hash::fnv1a64(host.as_bytes())
    )))
}

fn connect(path: &Path) -> Result<Option<UnixStream>> {
    match UnixStream::connect(path) {
        Ok(stream) => Ok(Some(stream)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

fn start(host: &str, path: &Path) -> Result<UnixStream> {
    let mut cmd = bn_core::tmux::tmux_command(&[
        "new-session",
        "-d",
        "-s",
        &format!("_ports-{host}-{}", std::process::id()),
    ]);
    if let Some(dir) = std::env::var_os("BN_SSH_DIR") {
        cmd.args(["-e", &format!("BN_SSH_DIR={}", dir.to_string_lossy())]);
    }
    let out = cmd
        .arg(std::env::current_exe()?)
        .args(["machine", "ports", "owner", host])
        .output()?;
    if !out.status.success() {
        return Err(error("owner_failed", String::from_utf8_lossy(&out.stderr)));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(stream) = connect(path)? {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(error(
        "owner_timeout",
        format!("no response from tmux port owner for {host}"),
    ))
}

pub(super) type Reply = std::result::Result<Vec<Row>, Error>;

fn exchange(mut stream: UnixStream, request: Request) -> Reply {
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(40)))?;
    stream.write_all(&serde_json::to_vec(&request)?)?;
    stream.shutdown(Shutdown::Write)?;
    serde_json::from_reader(std::io::BufReader::new(stream))?
}

pub(super) fn one(host: &str, request: Request) -> Result<Row> {
    let path = socket(host)?;
    let _guard = lock(&path.with_extension("lock"), true)?;
    let stream = match connect(&path)? {
        Some(s) => s,
        None if matches!(request, Request::Add(..) | Request::Restore(_)) => start(host, &path)?,
        None => return Err(error("not_active", "no active mapping for that host")),
    };
    exchange(stream, request)?
        .pop()
        .ok_or_else(|| error("not_active", host))
}

pub(super) fn current(host: &str) -> Reply {
    let path = socket(host)?;
    let _guard = lock(&path.with_extension("lock"), true)?;
    match connect(&path)? {
        Some(stream) => exchange(stream, Request::List),
        None => Ok(Vec::new()),
    }
}

// Never queue a passive preview behind a reconnect or a slow control operation.
pub(super) fn cached(host: &str) -> Result<Vec<Row>> {
    let socket = socket(host)?;
    if !socket.exists() || lock(&socket.with_extension("owner"), false).is_ok() {
        return Ok(Vec::new());
    }
    match fs::read(socket.with_extension("json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn live() -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    for entry in fs::read_dir(runtime()?)? {
        let entry = entry?;
        if entry.file_type()?.is_socket() && entry.path().extension().is_some_and(|s| s == "sock") {
            if let Some(stream) = connect(&entry.path())? {
                rows.extend(exchange(stream, Request::List)?);
            }
        }
    }
    Ok(rows)
}
