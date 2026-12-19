use super::*;
use crate::cli::worker_cmd::ComputeArgs;
use crate::Envelope;
use bn_core::worker::transport::{self, RealSshRunner, SshOptions, SshRun, SshRunner};
use serde_json::json;
use std::io::{ErrorKind, Write};
use std::time::Duration;

pub(super) struct Client<'a> {
    pub(super) argv: Vec<String>,
    pub(super) ssh: &'a dyn SshRunner,
}

impl Client<'_> {
    fn new(cfg: &Config, host: &str) -> Result<Self> {
        transport::resolve_host(cfg, host).map_err(Error::other)?;
        let mut argv = vec![
            "-T".into(),
            "-oClearAllForwardings=yes".into(),
            "-oForwardAgent=no".into(),
            "-oForwardX11=no".into(),
            "-oControlPath=none".into(),
            "-oControlMaster=no".into(),
        ];
        if std::env::var_os("BN_SSH_DIR").is_some() {
            argv.push("-F".into());
            argv.push(
                crate::connect::ssh_dir()
                    .join("config")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        argv.extend(transport::build_ssh_argv(
            &SshOptions::default(),
            host,
            &["workspan", "worker", "compute-v1"],
        ));
        Ok(Self {
            argv,
            ssh: &RealSshRunner,
        })
    }

    pub(super) fn call(&self, request: &Request) -> Result<Reply> {
        let data = serde_json::to_vec(request)?;
        if data.len() > REQUEST_LIMIT {
            return Err(Error::other("oversized compute-v1 request"));
        }
        let run = self
            .ssh
            .run(&self.argv, Some(&data), Duration::from_secs(30));
        match run {
            SshRun::SpawnFailed(e) => Err(Error::other(e)),
            SshRun::Spawned {
                status: Some(0),
                stdout,
                ..
            } => serde_json::from_str::<std::result::Result<Reply, String>>(&stdout)
                .map_err(|_| Error::new(ErrorKind::InvalidData, "invalid compute-v1 response"))?
                .map_err(Error::other),
            SshRun::Spawned {
                status: None | Some(255),
                stderr,
                ..
            } => {
                let detail = stderr.to_ascii_lowercase();
                if detail.contains("permission denied")
                    || detail.contains("host key")
                    || detail.contains("host identification has changed")
                {
                    return Err(Error::other("SSH authentication or host-key check failed"));
                }
                Err(Error::new(
                    ErrorKind::ConnectionAborted,
                    "worker connection lost",
                ))
            }
            _ => Err(Error::new(
                ErrorKind::InvalidData,
                "worker unavailable or peer lacks compute-v1",
            )),
        }
    }

    fn query(&self, request: &Request, id: &str, generation: Option<&str>) -> Result<Receipt> {
        match self.call(request)? {
            Reply::Job(job)
                if job.request_id == id && generation.is_none_or(|g| g == job.generation) =>
            {
                Ok(job)
            }
            _ => Err(Error::new(
                ErrorKind::InvalidData,
                "unexpected compute receipt",
            )),
        }
    }

    pub(super) fn submit(&self, job: Job) -> Result<Receipt> {
        job.validate()?;
        let id = job.request_id.clone();
        let task = job.task()?;
        let receipt = match self.query(&Request::Submit(job), &id, None) {
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionAborted | ErrorKind::InvalidData
                ) =>
            {
                // Even SSH 255 can be a lost acknowledgement. Never replay the mutation.
                self.query(&Request::Status(id.clone()), &id, None).map_err(|reason| {
                    Error::other(format!(
                        "submission outcome unknown ({e}); check worker status by request ID {id}: {reason}"
                    ))
                })?
            }
            other => other?,
        };
        if receipt.task != task {
            return Err(Error::other("request ID belongs to a different submission"));
        }
        Ok(receipt)
    }
}

fn print_receipt(host: &str, job: &Receipt, json: bool) {
    if json {
        println!(
            "{}",
            Envelope::success("worker", json!({ "host": host, "job": job })).to_json()
        );
    } else {
        println!(
            "{host} {} {:?} revision={} generation={} log_bytes={}",
            job.request_id,
            job.state,
            job.revision,
            job.generation,
            job.log_size.map_or_else(|| "?".into(), |n| n.to_string())
        );
        if let Some(code) = job.exit_code {
            println!("exit: {code}");
        }
        if let Some(result) = &job.result {
            println!("{result}");
        }
    }
}

pub(super) fn compute(cfg: &Config, args: ComputeArgs, json: bool) -> Result<i32> {
    let local = Checkout::local()?;
    let host = &args.host;
    let client = Client::new(cfg, host)?;
    if args.submit {
        let revision = args
            .revision
            .ok_or_else(|| Error::other("missing --revision"))?;
        local.verify("local", &revision)?;
        let receipt = client.submit(Job {
            request_id: args
                .request_id
                .ok_or_else(|| Error::other("missing --request-id"))?,
            checkout: args.checkout,
            revision,
            memory_mb: args.memory_mb,
            command: args.command,
        })?;
        print_receipt(host, &receipt, json);
        return Ok(0);
    }
    let Reply::Preview(remote) = client.call(&Request::Inspect(args.checkout))? else {
        return Err(Error::other("missing compute preview"));
    };
    if json {
        println!(
            "{}",
            Envelope::success(
                "worker",
                json!({
                    "host": host, "local": local, "remote": remote, "submitted": false
                })
            )
            .to_json()
        );
    } else {
        let describe = |c: &Checkout| {
            format!(
                "{} ({})",
                c.revision,
                if c.dirty { "dirty" } else { "clean" }
            )
        };
        println!(
            "local: {}\n{host} ({}): {}",
            describe(&local),
            remote.node,
            describe(&remote.checkout)
        );
        let c = remote.capacity;
        println!(
            "slots: {}/{} in use, {:?}, memory: {} MiB available, CPUs: {}",
            remote.running,
            remote.slots,
            c.status(),
            c.mem_available_mb
                .map_or_else(|| "?".into(), |mb| mb.to_string()),
            c.nproc
        );
        println!("capabilities: {}", remote.capabilities.join(", "));
        println!(
            "Preview only. Submit with --submit --request-id ID --revision SHA -- COMMAND ..."
        );
    }
    Ok(0)
}

pub(super) fn status(
    cfg: &Config,
    host: &str,
    id: &str,
    cancel: Option<String>,
    json: bool,
) -> Result<i32> {
    attempt_id(id)?;
    let request = match &cancel {
        Some(generation) => Request::Cancel {
            request_id: id.into(),
            generation: generation.clone(),
        },
        None => Request::Status(id.into()),
    };
    let receipt = Client::new(cfg, host)?.query(&request, id, cancel.as_deref())?;
    print_receipt(host, &receipt, json);
    Ok(0)
}

pub(super) fn log(
    cfg: &Config,
    host: &str,
    id: &str,
    mut generation: Option<String>,
    mut offset: u64,
    follow: bool,
    json: bool,
) -> Result<i32> {
    attempt_id(id)?;
    let client = Client::new(cfg, host)?;
    let mut retries = 0;
    loop {
        let request = Request::Log {
            request_id: id.into(),
            generation: generation.clone(),
            offset,
        };
        let receipt = match client.query(&request, id, generation.as_deref()) {
            Ok(receipt) => receipt,
            Err(e) if follow && retries < 5 && e.kind() == ErrorKind::ConnectionAborted => {
                std::thread::sleep(Duration::from_secs(1 << retries));
                retries += 1;
                continue;
            }
            Err(e) => {
                return Err(Error::other(format!(
                    "{e}; resume worker log {host} {id} --offset {offset}{}",
                    generation.map_or_else(String::new, |g| format!(" --generation {g}"))
                )))
            }
        };
        retries = 0;
        let log_size = receipt
            .log_size
            .ok_or_else(|| Error::other("missing log size"))?;
        let chunk = receipt
            .log
            .as_ref()
            .ok_or_else(|| Error::other("missing log data"))?;
        if chunk.offset != offset
            || chunk.next_offset > log_size
            || chunk.next_offset.checked_sub(offset) != Some(chunk.bytes.len() as u64)
            || (chunk.bytes.is_empty() && offset < log_size)
        {
            return Err(Error::other("invalid compute log offset"));
        }
        if json {
            print_receipt(host, &receipt, true);
            if !follow {
                return Ok(0);
            }
        } else {
            let mut out = io::stdout().lock();
            out.write_all(&chunk.bytes)?;
            out.flush()?;
        }
        offset = chunk.next_offset;
        generation = Some(receipt.generation);
        if offset < log_size {
            continue;
        }
        if !follow {
            if !json {
                eprintln!("next offset: {offset}");
            }
            return Ok(0);
        }
        match receipt.state {
            State::Succeeded => return Ok(0),
            State::Lost => return Err(Error::other("compute owner lost; reconcile on the worker")),
            State::Failed => {
                return Ok(receipt
                    .exit_code
                    .and_then(|v| i32::try_from(v).ok())
                    .filter(|code| *code > 0)
                    .unwrap_or(1))
            }
            _ => std::thread::sleep(Duration::from_secs(1)),
        }
    }
}
