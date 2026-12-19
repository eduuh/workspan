//! One-shot workspace requests. Only the owning peer may resolve a checkout or open a file.
use crate::cmd::agent::{mesh::REMOTE_PATH, safe_ssh_host};
use crate::Config;
use bn_core::worker::transport::{shq, RealSshRunner, SshRun, SshRunner};
use bn_wt::wt_pool::workspace::{self, Entry};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

mod resume;
#[cfg(unix)]
mod transfer;

pub(crate) use resume::{find_live, remember, resume, valid_session};
#[cfg(unix)]
pub(crate) use transfer::send;

type Result<T> = io::Result<T>;
const PEER: &[&str] = &["workspan", "machine", "handoff-v1"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Target {
    workspace: String,
    repo: String,
    branch: String,
    worktree: PathBuf,
}

impl Target {
    fn new(name: &str, e: &Entry) -> Self {
        Self {
            workspace: name.to_owned(),
            repo: e.repo.clone(),
            branch: e.branch.clone(),
            worktree: e.worktree.clone(),
        }
    }

    fn verify(&self, cfg: &Config) -> Result<()> {
        let root = &self.worktree;
        let path = root
            .to_str()
            .ok_or_else(|| io::Error::other("invalid worktree path"))?;
        let branch =
            bn_wt::wt::git_out(&["-C", path, "symbolic-ref", "--quiet", "--short", "HEAD"]);
        if !root.is_absolute()
            || !root.symlink_metadata()?.is_dir()
            || !root.join(".git").exists()
            || branch.as_deref() != Some(&self.branch)
            || !bn_core::resolver::resolve(cfg, root)
                .is_ok_and(|id| id.repo.eq_ignore_ascii_case(&self.repo))
        {
            return Err(io::Error::other("workspace checkout missing or changed"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Member {
    target: Target,
    window: Option<String>,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Inspect(String),
    #[cfg(unix)]
    File(transfer::FileRequest),
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Members(Vec<Member>),
    #[cfg(unix)]
    Ready,
    #[cfg(unix)]
    Verified(transfer::Stamp),
}

fn manifest(name: &str) -> Result<Vec<Entry>> {
    workspace::load(name)
        .filter(|ws| ws.name == name)
        .map(|ws| ws.entries)
        .ok_or_else(|| io::Error::other(format!("no workspace named {name:?} on this machine")))
}

fn remote_entries(name: &str) -> Result<Vec<Entry>> {
    let entries: Vec<_> = manifest(name)?
        .into_iter()
        .filter(|e| !e.is_local())
        .collect();
    if entries.is_empty() {
        return Err(io::Error::other(
            "workspace has no remote entries; specify --host to look up a peer",
        ));
    }
    Ok(entries)
}

pub(crate) fn ssh_args(cfg: &Config, host: &str, command: &[&str]) -> Result<Vec<String>> {
    if !safe_ssh_host(host)
        || !bn_core::hosts::load_interactive(&crate::connect::ssh_dir(), &cfg.hosts)
            .iter()
            .any(|h| h.alias == host)
    {
        return Err(io::Error::other(format!("unknown SSH host {host:?}")));
    }
    let mut args = vec![];
    if std::env::var_os("BN_SSH_DIR").is_some() {
        args.push("-F".into());
        args.push(
            crate::connect::ssh_dir()
                .join("config")
                .to_string_lossy()
                .into_owned(),
        );
    }
    args.extend(
        [
            "-T",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oControlPath=none",
            "-oClearAllForwardings=yes",
            "-oForwardAgent=no",
            "-oForwardX11=no",
            "-oConnectTimeout=5",
            "-oServerAliveInterval=10",
            "-oServerAliveCountMax=3",
            "--",
            host,
        ]
        .map(String::from),
    );
    let command = command
        .iter()
        .map(|arg| shq(arg))
        .collect::<Vec<_>>()
        .join(" ");
    args.push(format!("{REMOTE_PATH} {command}"));
    Ok(args)
}

fn query(args: &[String], input: Option<&[u8]>) -> Result<String> {
    match RealSshRunner.run(args, input, Duration::from_secs(10)) {
        SshRun::Spawned {
            status: Some(0),
            stdout,
            ..
        } => Ok(stdout),
        SshRun::Spawned {
            status: None | Some(255),
            ..
        } => Err(io::Error::other("offline or SSH refused")),
        SshRun::SpawnFailed(e) => Err(io::Error::other(e)),
        _ => Err(io::Error::other("target missing or peer unsupported")),
    }
}

fn inspect(cfg: &Config, host: &str, name: &str) -> Result<Vec<Member>> {
    if !workspace::valid_name(name) {
        return Err(io::Error::other("invalid workspace name"));
    }
    let mut request = vec![];
    header(&mut request, &Request::Inspect(name.into()))?;
    let data = query(&ssh_args(cfg, host, PEER)?, Some(&request))?;
    match reply(data.as_bytes())? {
        Reply::Members(members) if members.iter().all(|m| m.target.workspace == name) => {
            Ok(members)
        }
        _ => Err(io::Error::other("unexpected workspace response")),
    }
}

fn header(mut out: impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn read_header(input: impl BufRead) -> Result<String> {
    let mut line = String::new();
    input.take(1024 * 1024).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(io::Error::other(
            "incomplete response or peer lacks handoff-v1",
        ));
    }
    Ok(line)
}

fn reply(input: impl BufRead) -> Result<Reply> {
    serde_json::from_str::<std::result::Result<Reply, String>>(&read_header(input)?)
        .map_err(|_| io::Error::other("unsupported peer: handoff-v1 required"))?
        .map_err(io::Error::other)
}

fn serve(cfg: &Config, mut input: impl BufRead) -> Result<(Reply, Option<std::fs::File>)> {
    match serde_json::from_str(&read_header(&mut input)?)? {
        Request::Inspect(name) => {
            let windows = resume::windows();
            let members = manifest(&name)?
                .iter()
                .filter(|e| e.is_local())
                .map(|e| {
                    let target = Target::new(&name, e);
                    let window = target
                        .verify(cfg)
                        .ok()
                        .and_then(|_| resume::window(&target, &windows));
                    Member { target, window }
                })
                .collect();
            Ok((Reply::Members(members), None))
        }
        #[cfg(unix)]
        Request::File(request) => transfer::serve(cfg, request, input),
    }
}

pub(crate) fn peer(cfg: &Config) {
    let (response, file) = match serve(cfg, io::stdin().lock()) {
        Ok((reply, file)) => (Ok(reply), file),
        Err(e) => (Err(e.to_string()), None),
    };
    let mut out = io::stdout().lock();
    header(&mut out, &response).unwrap_or_else(|e| crate::fail(&e.to_string()));
    if let Some(mut file) = file {
        io::copy(&mut file, &mut out).unwrap_or_else(|e| crate::fail(&e.to_string()));
    }
}

#[cfg(not(unix))]
pub(crate) fn send(_: &Config, _: &str, _: &crate::cli::machine_cmd::SendArgs, json: bool) {
    crate::fail_json(
        json,
        "machine-send",
        "unsupported",
        "Workspace file transfer needs Unix or WSL.",
    )
}
