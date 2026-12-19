//! A remote app is a generation-fenced compute request plus local fixed-port consumers.
use super::{client::Client, Reply, Request, State};
use crate::cli::machine_cmd::AppCmd;
use crate::cmd::{machine, ports};
use crate::{fail_json, json_ok, Config};
use bn_core::worker::transport::RealSshRunner;
use serde::{Deserialize, Serialize};
use std::io::{Error, ErrorKind, Result};
use std::time::{Duration, Instant};

mod server;
pub(super) use server::handle;

#[derive(Serialize, Deserialize)]
pub(super) enum Operation {
    Start {
        repo: String,
        ports: Vec<u16>,
        request_id: String,
    },
    Status {
        repo: String,
    },
    Stop {
        repo: String,
        generation: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) struct Status {
    repo: String,
    request_id: String,
    generation: String,
    revision: String,
    state: State,
    exit_code: Option<i64>,
    ports: Vec<u16>,
    ready: Vec<u16>,
    issue: Option<String>,
}

fn validate(ports: &[u16]) -> Result<()> {
    if ports.is_empty() || ports.contains(&0) || ports.windows(2).any(|w| w[0] >= w[1]) {
        return Err(Error::other("expected distinct, nonzero app ports"));
    }
    Ok(())
}

fn call(client: &Client, repo: &str, op: Operation) -> Result<Option<Status>> {
    match client.call(&Request::App(op))? {
        Reply::App(None) => Ok(None),
        Reply::App(Some(status)) if status.repo == repo => {
            validate(&status.ports)?;
            Ok(Some(status))
        }
        _ => Err(Error::other("unexpected app response")),
    }
}

fn client(cfg: &Config, host: &str, repo: &str) -> Result<Client<'static>> {
    if !machine::fleet::valid_repo(repo) {
        return Err(Error::other("invalid repository name"));
    }
    let argv = machine::handoff::ssh_args(cfg, host, &["workspan", "worker", "compute-v1"])?;
    Ok(Client {
        argv,
        ssh: &RealSshRunner,
    })
}

fn start(
    client: &Client,
    repo: &str,
    host: &str,
    mut requested: Vec<u16>,
    wait: u64,
) -> Result<Status> {
    requested.sort_unstable();
    validate(&requested)?;
    let read = || call(client, repo, Operation::Status { repo: repo.into() });
    let id = format!("app-{}", bn_core::cmds::Record::new_id()?);
    let start = Operation::Start {
        repo: repo.into(),
        ports: requested.clone(),
        request_id: id.clone(),
    };
    let mut status = match call(client, repo, start) {
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::ConnectionAborted | ErrorKind::InvalidData
            ) =>
        {
            read()
                .map_err(|_| {
                    Error::other(format!(
                        "{e}; app start unconfirmed, check status before retrying"
                    ))
                })?
                .filter(|s| s.request_id == id)
        }
        other => other?,
    }
    .ok_or_else(|| Error::other("app start unconfirmed; check status before retrying"))?;
    let began = Instant::now();
    let mut delay = 1;
    loop {
        if status.ports != requested {
            return Err(Error::other(
                "the running app declares different ports; stop it before changing them",
            ));
        }
        if let Some(issue) = status.issue {
            return Err(Error::other(format!(
                "{issue}; no forwarding added, use app stop to cancel"
            )));
        }
        if !matches!(status.state, State::Pending | State::Running) {
            return Err(Error::other(format!(
                "app {:?}; inspect worker log {host} {} and stop the app before restarting",
                status.state, status.request_id
            )));
        }
        if status.ready == requested && status.state == State::Running {
            ports::attach_app(host, &requested, &format!("app:{repo}"))?;
            return Ok(status);
        }
        if wait == 0 {
            return Ok(status);
        }
        let remaining = Duration::from_secs(wait).saturating_sub(began.elapsed());
        if remaining.is_zero() {
            return Err(Error::other(format!(
                "timed out waiting for owned loopback ports; check worker log {host} {}",
                status.request_id
            )));
        }
        std::thread::sleep(remaining.min(Duration::from_secs(delay)));
        delay = (delay * 2).min(10);
        status = read()?
            .filter(|s| s.generation == status.generation)
            .ok_or_else(|| Error::other("the app exited or changed generation while waiting"))?;
    }
}

fn run(cfg: &Config, action: AppCmd, json: bool) -> Result<()> {
    let (host, repo, result) = match action {
        AppCmd::Start {
            host,
            repo,
            ports,
            wait_seconds,
        } => {
            let status = start(
                &client(cfg, &host, &repo)?,
                &repo,
                &host,
                ports,
                wait_seconds,
            )?;
            (host, repo, Some(status))
        }
        AppCmd::Status { ref host, ref repo } | AppCmd::Stop { ref host, ref repo } => {
            let client = client(cfg, host, repo)?;
            let mut current = call(&client, repo, Operation::Status { repo: repo.clone() })?;
            if matches!(action, AppCmd::Stop { .. }) {
                if let Some(active) = current {
                    current = call(
                        &client,
                        repo,
                        Operation::Stop {
                            repo: repo.clone(),
                            generation: active.generation,
                        },
                    )?;
                }
                if current.is_none() {
                    ports::detach_app(host, &format!("app:{repo}"))?;
                }
            }
            (host.clone(), repo.clone(), current)
        }
    };
    let forwarded = ports::app_mappings(&host, &format!("app:{repo}"))?;
    if json {
        json_ok(
            "machine-app",
            serde_json::json!({"host":host,"repo":repo,"app":result,"forwarded":forwarded}),
        );
    } else if let Some(s) = result {
        println!(
            "{host}:{repo} {:?} {}  ready: {:?}  forwarded: {forwarded:?}",
            s.state, s.request_id, s.ready
        );
        if let Some(issue) = s.issue {
            eprintln!("{}", issue.replace(char::is_control, ""));
        }
    } else {
        println!("{host}:{repo} stopped");
    }
    Ok(())
}

pub(crate) fn emit(cfg: &Config, action: AppCmd, json: bool) {
    run(cfg, action, json)
        .unwrap_or_else(|e| fail_json(json, "machine-app", "app_failed", &e.to_string()));
}
