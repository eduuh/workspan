//! Compute uses the same admission database as agents. Only the tmux owner spawns
//! or signals a payload; the SSH peer exchanges bounded requests and receipts.
use crate::{Config, WorkerCmd};
use bn_core::worker::capacity::Capacity;
use serde::{Deserialize, Serialize};
use std::io::{self, Error, Result};
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub(crate) mod app;
mod client;
mod peer;
#[cfg(unix)]
mod runner;
#[cfg(test)]
mod tests;

const REQUEST_LIMIT: usize = 32 * 1024;
const LOG_CHUNK: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
enum Request {
    #[cfg(unix)]
    App(app::Operation),
    Inspect(PathBuf),
    Submit(Job),
    Status(String),
    Log {
        request_id: String,
        generation: Option<String>,
        offset: u64,
    },
    Cancel {
        request_id: String,
        generation: String,
    },
}

#[derive(Serialize, Deserialize)]
enum Reply {
    #[cfg(unix)]
    App(Option<app::Status>),
    Preview(Preview),
    Job(Receipt),
}

#[derive(Serialize, Deserialize)]
struct Preview {
    node: String,
    checkout: Checkout,
    capacity: Capacity,
    capabilities: Vec<String>,
    slots: usize,
    running: usize,
}

#[derive(Serialize, Deserialize)]
struct Checkout {
    revision: String,
    dirty: bool,
}

impl Checkout {
    fn local() -> Result<Self> {
        Self::inspect(&std::env::current_dir()?, false)
    }

    fn remote(root: &Path) -> Result<Self> {
        if !root.is_absolute() || !root.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err(Error::other("expected an absolute remote checkout root"));
        }
        Self::inspect(root, true)
    }

    fn inspect(root: &Path, require_root: bool) -> Result<Self> {
        let git = |args: &[&str]| -> Result<Vec<u8>> {
            let output = crate::git::git_command(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .current_dir(root)
                .output()?;
            if !output.status.success() {
                return Err(Error::other("cannot verify Git checkout"));
            }
            Ok(output.stdout)
        };
        if require_root {
            let top =
                String::from_utf8(git(&["rev-parse", "--show-toplevel"])?).map_err(Error::other)?;
            if Path::new(top.trim_end_matches('\n')).canonicalize()? != root.canonicalize()? {
                return Err(Error::other("remote path is not a Git checkout root"));
            }
        }
        let revision = String::from_utf8(git(&["rev-parse", "--verify", "HEAD^{commit}"])?)
            .map_err(Error::other)?
            .trim()
            .to_owned();
        let dirty = !git(&[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ])?
        .is_empty();
        Ok(Self { revision, dirty })
    }

    fn verify(&self, side: &str, revision: &str) -> Result<()> {
        if self.dirty {
            return Err(Error::other(format!(
                "{side} checkout is dirty; commit or clean it first"
            )));
        }
        if self.revision != revision {
            return Err(Error::other(format!(
                "{side} checkout is at {}, not {revision}",
                self.revision
            )));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Job {
    request_id: String,
    checkout: PathBuf,
    revision: String,
    memory_mb: u64,
    command: Vec<String>,
}

impl Job {
    fn validate(&self) -> Result<()> {
        attempt_id(&self.request_id)?;
        if !matches!(self.revision.len(), 40 | 64)
            || !self.revision.bytes().all(|b| b.is_ascii_hexdigit())
            || !self.checkout.is_absolute()
            || self.memory_mb == 0
            || self.command.first().is_none_or(String::is_empty)
            || self.command.iter().any(|s| s.contains('\0'))
        {
            return Err(Error::other("expected an absolute checkout, full revision, positive memory estimate and command"));
        }
        Ok(())
    }

    // Bind retries to the original command without putting command arguments in worker status.
    fn task(&self) -> Result<String> {
        let digest = bn_core::release::assets::sha256(&serde_json::to_vec(self)?[..])?;
        Ok(format!("compute:{}:{digest}", self.revision))
    }
}

fn attempt_id(id: &str) -> Result<String> {
    if id.is_empty()
        || id.len() > 64
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(Error::other(
            "invalid request ID: use 1–64 letters, digits, '-' or '_'",
        ));
    }
    Ok(format!("compute-{id}"))
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    request_id: String,
    generation: String,
    node: String,
    revision: String,
    task: String,
    state: State,
    exit_code: Option<i64>,
    result: Option<String>,
    log_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<Chunk>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum State {
    Pending,
    Running,
    Stopping,
    Lost,
    Succeeded,
    Failed,
}

#[derive(Serialize, Deserialize)]
struct Chunk {
    offset: u64,
    next_offset: u64,
    bytes: Vec<u8>,
}

pub(super) fn emit(cfg: &Config, action: WorkerCmd, json: bool) -> Result<i32> {
    match action {
        WorkerCmd::ComputePeer => peer::serve(cfg, io::stdin().lock(), io::stdout().lock()),
        #[cfg(unix)]
        WorkerCmd::ComputeRun {
            request_id,
            generation,
            registry,
        } => runner::run(&registry, &request_id, &generation),
        WorkerCmd::Compute(args) => client::compute(cfg, args, json),
        WorkerCmd::Status {
            host: Some(host),
            request_id: Some(id),
        } => client::status(cfg, &host, &id, None, json),
        WorkerCmd::Cancel {
            host,
            request_id,
            generation,
        } => client::status(cfg, &host, &request_id, Some(generation), json),
        WorkerCmd::Log {
            host,
            request_id,
            generation,
            offset,
            follow,
        } => client::log(cfg, &host, &request_id, generation, offset, follow, json),
        _ => Err(Error::other("unsupported compute operation")),
    }
}
