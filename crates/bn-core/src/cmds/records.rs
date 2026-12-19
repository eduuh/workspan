use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::flock::{self, FlockOutcome};
use crate::runner::{CommandRunner, RealRunner};

pub fn records_root() -> io::Result<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
        .ok_or_else(|| io::Error::other("cannot locate command cache"))?;
    Ok(std::path::absolute(cache)?.join("bn/commands/runs"))
}

pub fn workspace(cwd: &Path) -> io::Result<PathBuf> {
    let cwd = cwd.canonicalize()?;
    let output = RealRunner.run_with_timeout(
        "git",
        &["-C", &cwd.to_string_lossy(), "rev-parse", "--show-toplevel"],
        Duration::from_secs(5),
    );
    if output.success {
        Path::new(output.stdout.trim_end_matches('\n')).canonicalize()
    } else {
        Ok(cwd)
    }
}

fn workspace_key(workspace: &Path) -> String {
    ring::digest::digest(
        &ring::digest::SHA256,
        workspace.as_os_str().as_encoded_bytes(),
    )
    .as_ref()
    .iter()
    .map(|byte| format!("{byte:02x}"))
    .collect()
}

pub fn valid_id(id: &str) -> bool {
    let Some((stamp, nonce)) = id.split_once('-') else {
        return false;
    };
    stamp.len() == 20 && stamp.bytes().all(|b| b.is_ascii_digit()) && hex_key(nonce, 32)
}

pub(super) fn hex_key(id: &str, len: usize) -> bool {
    id.len() == len
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= 256 && !value.chars().any(char::is_control)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Passed,
    Failed,
    Cancelled,
    TimedOut,
    #[serde(skip_deserializing)]
    Unknown,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "RUN",
            Self::Passed => "PASS",
            Self::Failed => "FAIL",
            Self::Cancelled => "CANCEL",
            Self::TimedOut => "TIMEOUT",
            Self::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Correlation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_run_id: Option<String>,
}

impl Correlation {
    pub fn current() -> Self {
        let read = |key: &str| {
            let value = std::env::var(format!("BN_CMD_{}", key.to_uppercase())).ok()?;
            if value.is_empty() {
                return None;
            }
            if !identifier(&value) {
                eprintln!("run: ignoring invalid correlation field: {key}");
                return None;
            }
            Some(value)
        };
        Self {
            task_uid: read("task_uid"),
            attempt_id: read("attempt_id"),
            session_id: read("session_id"),
            node_id: read("node_id"),
            verification_run_id: read("verification_run_id"),
        }
    }

    fn valid(&self) -> bool {
        [
            &self.task_uid,
            &self.attempt_id,
            &self.session_id,
            &self.node_id,
            &self.verification_run_id,
        ]
        .into_iter()
        .flatten()
        .all(|s| identifier(s))
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub workspace: PathBuf,
    pub cwd: PathBuf,
    pub command: Vec<String>,
    pub label: String,
    pub interval: f64,
    pub idle_after: f64,
    pub started_at: f64,
    pub finished_at: Option<f64>,
    pub duration: f64,
    pub state: State,
    pub exit_code: Option<i32>,
    pub log: PathBuf,
    #[serde(flatten)]
    pub correlation: Correlation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup_complete: Option<bool>,
}

impl Record {
    pub fn new_id() -> io::Result<String> {
        use ring::rand::SecureRandom;
        let mut nonce = [0u8; 16];
        ring::rand::SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| io::Error::other("could not generate command run id"))?;
        nonce[6] = (nonce[6] & 0x0f) | 0x40;
        nonce[8] = (nonce[8] & 0x3f) | 0x80;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Ok(format!(
            "{:020}-{:032x}",
            stamp.as_nanos(),
            u128::from_be_bytes(nonce)
        ))
    }

    pub fn path(&self) -> io::Result<PathBuf> {
        Ok(records_root()?
            .join(workspace_key(&self.workspace))
            .join(format!("{}.json", self.id)))
    }

    fn valid(&self, path: &Path) -> bool {
        let paths = [&self.workspace, &self.cwd, &self.log];
        valid_id(&self.id)
            && path.file_stem().and_then(|s| s.to_str()) == Some(&self.id)
            && paths
                .iter()
                .all(|p| p.is_absolute() && !p.as_os_str().as_encoded_bytes().contains(&0))
            && !self.label.contains('\0')
            && !self.command.is_empty()
            && self.command.iter().all(|arg| !arg.contains('\0'))
            && self.correlation.valid()
            && self.duration >= 0.0
            && self.interval > 0.0
            && self.idle_after > 0.0
            && self.timeout_seconds.is_none_or(|t| t > 0.0)
            && self.signal.is_none_or(|s| s > 0)
            && match (self.state, self.exit_code, self.finished_at) {
                (State::Running, None, None) => true,
                (state, Some(code), Some(_)) if code >= 0 => match state {
                    State::Passed => code == 0 && self.cleanup_complete != Some(false),
                    State::Failed => code != 0 || self.cleanup_complete == Some(false),
                    State::Cancelled | State::TimedOut => true,
                    _ => false,
                },
                _ => false,
            }
    }

    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let invalid = |what: &str| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{what}: {}", path.display()),
            )
        };
        if !path.symlink_metadata()?.is_file() {
            return Err(invalid("not a regular record file"));
        }
        let mut opts = File::options();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("not a regular record file"));
        }
        let record: Self = serde_json::from_reader(io::BufReader::new(file))
            .map_err(|_| invalid("invalid run record"))?;
        if !record.valid(path) {
            return Err(invalid("invalid run record"));
        }
        if path
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            != Some(workspace_key(&record.workspace).as_str())
        {
            return Err(invalid("record workspace/cache key mismatch"));
        }
        Ok(record)
    }
}

fn live(path: &Path) -> io::Result<bool> {
    let lock = match File::open(path.with_extension("lock")) {
        Ok(lock) => lock,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match flock::try_lock(&lock) {
        FlockOutcome::Held => Ok(true),
        FlockOutcome::Acquired => Ok(false),
        FlockOutcome::Failed(error) => Err(io::Error::other(error)),
    }
}

pub fn history(cwd: &Path) -> io::Result<Vec<Record>> {
    let dir = records_root()?.join(workspace_key(&workspace(cwd)?));
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut records = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let mut record = Record::read(&path)?;
        if record.state == State::Running {
            if live(&path)? {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default();
                record.duration = (now.as_secs_f64() - record.started_at).max(0.0);
            } else {
                // The lock may have been released after the writer committed a terminal result.
                record = Record::read(&path)?;
                if record.state == State::Running {
                    record.state = State::Unknown;
                }
            }
        }
        records.push(record);
    }
    records.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(records)
}
