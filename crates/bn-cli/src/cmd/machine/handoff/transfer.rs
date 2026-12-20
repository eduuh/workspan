use super::{
    header, inspect, manifest, remote_entries, reply, ssh_args, Config, Reply, Request, Result,
    Target, PEER,
};
use crate::cli::machine_cmd::SendArgs;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::path::Path;
use std::process::{Command, Stdio};

mod files;
use files::Location;

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Stamp {
    bytes: u64,
    sha256: String,
}

impl Stamp {
    fn read(file: &mut File) -> Result<Self> {
        file.rewind()?;
        let run = |tool: &str, args: &[&str]| {
            Command::new(tool)
                .args(args)
                .stdin(file.try_clone()?)
                .output()
        };
        let output = match run("sha256sum", &[]) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => run("shasum", &["-a", "256"])?,
            other => other?,
        };
        file.rewind()?;
        let digest = String::from_utf8_lossy(&output.stdout);
        let sha256 = digest
            .split_whitespace()
            .next()
            .filter(|s| {
                output.status.success() && s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or_else(|| io::Error::other("could not verify SHA-256"))?;
        Ok(Self {
            bytes: file.metadata()?.len(),
            sha256: sha256.to_owned(),
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct FileRequest {
    target: Target,
    path: String,
    operation: Operation,
}

#[derive(Serialize, Deserialize)]
enum Operation {
    Read,
    Write { stamp: Stamp, overwrite: bool },
}

pub(super) fn serve(
    cfg: &Config,
    request: FileRequest,
    input: impl Read,
) -> Result<(Reply, Option<File>)> {
    let target = request.target;
    if !manifest(&target.workspace)?
        .iter()
        .any(|e| e.is_local() && Target::new(&target.workspace, e) == target)
    {
        return Err(io::Error::other("workspace entry missing or changed"));
    }
    target.verify(cfg)?;
    let location = Location::workspace(&target.worktree, &request.path)?;
    match request.operation {
        Operation::Read => {
            let mut file = location.source()?;
            let stamp = Stamp::read(&mut file)?;
            Ok((Reply::Verified(stamp), Some(file)))
        }
        Operation::Write { stamp, overwrite } => {
            location.check_destination(overwrite)?;
            // Never stream the caller's file into a missing, stale or incompatible peer.
            header(io::stdout().lock(), &Ok::<_, String>(Reply::Ready))?;
            let staged = location.receive(input, &stamp, overwrite)?;
            target.verify(cfg)?;
            staged.publish()?;
            Ok((Reply::Verified(stamp), None))
        }
    }
}

fn select(cfg: &Config, name: &str, args: &SendArgs) -> Result<(String, Target)> {
    let candidates: Vec<_> = match args.host.as_deref() {
        Some(host) => inspect(cfg, host, name)?
            .into_iter()
            .map(|m| (host.to_owned(), m.target))
            .collect(),
        None => remote_entries(name)?
            .iter()
            .filter_map(|e| Some((e.host.clone()?, Target::new(name, e))))
            .collect(),
    };
    let mut matching = candidates.into_iter().filter(|(_, t)| {
        args.repo
            .as_deref()
            .is_none_or(|repo| repo.eq_ignore_ascii_case(&t.repo))
    });
    let selected = matching
        .next()
        .ok_or_else(|| io::Error::other("no matching workspace entry"))?;
    if matching.next().is_some() {
        return Err(io::Error::other(
            "ambiguous workspace; specify --host and/or --repo",
        ));
    }
    Ok(selected)
}

fn transfer(cfg: &Config, name: &str, args: &SendArgs, json: bool) -> Result<()> {
    let [source, destination] = args.args.as_slice() else {
        return Err(io::Error::other(
            "expected exactly one source and destination",
        ));
    };
    let (local, remote) = if args.retrieve {
        (destination, source)
    } else {
        (source, destination)
    };
    files::validate(remote)?;
    let (host, target) = select(cfg, name, args)?;
    let local = Location::local(Path::new(local))?;
    let endpoint = format!("{host}:{name}/{}:{}/{}", target.repo, target.branch, remote);
    let (from, to) = if args.retrieve {
        (endpoint, destination.clone())
    } else {
        (source.clone(), endpoint)
    };
    if !json {
        eprintln!("{from:?} → {to:?}");
    }
    let mut source = if args.retrieve {
        local.check_destination(args.overwrite)?;
        None
    } else {
        Some(local.source()?)
    };
    let operation = match &mut source {
        Some(file) => Operation::Write {
            stamp: Stamp::read(file)?,
            overwrite: args.overwrite,
        },
        None => Operation::Read,
    };
    let request = FileRequest {
        target,
        path: remote.clone(),
        operation,
    };
    let argv = ssh_args(cfg, &host, PEER)?;
    let stamp = exchange(&argv, request, source, &local, args.overwrite)?;
    if json {
        crate::json_ok(
            "machine-send",
            serde_json::json!({
                "source": from, "destination": to, "bytes": stamp.bytes, "sha256": stamp.sha256,
            }),
        );
    } else {
        println!("Verified {} bytes (SHA-256 {})", stamp.bytes, stamp.sha256);
    }
    Ok(())
}

fn exchange(
    argv: &[String],
    request: FileRequest,
    source: Option<File>,
    local: &Location,
    overwrite: bool,
) -> Result<Stamp> {
    let mut child = Command::new("ssh")
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("no SSH input"))?;
    let mut output = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no SSH output"))?,
    );
    let request = Request::File(request);
    let result = (|| {
        header(&mut input, &request)?;
        if let Some(mut file) = source {
            if !matches!(reply(&mut output)?, Reply::Ready) {
                return Err(io::Error::other("peer did not confirm destination"));
            }
            io::copy(&mut file, &mut input)?;
        }
        drop(input);
        let Reply::Verified(stamp) = reply(&mut output)? else {
            return Err(io::Error::other("unexpected workspace response"));
        };
        let staged = match request {
            Request::File(FileRequest {
                operation:
                    Operation::Write {
                        stamp: expected, ..
                    },
                ..
            }) => {
                if expected != stamp {
                    return Err(io::Error::other("remote verification failed"));
                }
                None
            }
            _ => Some(local.receive(output, &stamp, overwrite)?),
        };
        Ok((stamp, staged))
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let (stamp, staged) = result?;
    if !status.success() {
        return Err(io::Error::other(
            "SSH failed; check the destination before retrying",
        ));
    }
    if let Some(staged) = staged {
        staged.publish()?;
    }
    Ok(stamp)
}

pub(crate) fn send(cfg: &Config, name: &str, args: &SendArgs, json: bool) {
    if let Err(e) = transfer(cfg, name, args, json) {
        crate::fail_json(json, "machine-send", "transfer_failed", &e.to_string());
    }
}
