use super::*;
use crate::cmd::worker::{admit_and_launch, is_alive, read_mem_available_mb};
use bn_core::worker::{self, registry::*};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

pub(super) fn serve(cfg: &Config, input: impl Read, output: impl Write) -> io::Result<i32> {
    let result = (|| -> io::Result<Reply> {
        let mut data = Vec::new();
        input
            .take(REQUEST_LIMIT as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() > REQUEST_LIMIT {
            return Err(Error::other("oversized compute-v1 request"));
        }
        handle(cfg, serde_json::from_slice(&data)?)
    })();
    serde_json::to_writer(output, &result.map_err(|e| e.to_string()))?;
    Ok(0)
}

fn handle(cfg: &Config, request: Request) -> io::Result<Reply> {
    let path = std::path::absolute(worker::registry_path())?;
    let mut reg = Registry::open(&path).map_err(Error::other)?;
    let job = match request {
        #[cfg(unix)]
        Request::App(operation) => {
            return app::handle(cfg, &path, &mut reg, operation).map(Reply::App)
        }
        Request::Inspect(root) => {
            let checkout = Checkout::remote(&root)?;
            let status = worker::status::build(&reg, &root, Some(cfg)).map_err(Error::other)?;
            return Ok(Reply::Preview(Preview {
                node: status.node.node_id,
                checkout,
                capabilities: status.node.labels,
                capacity: status.capacity,
                slots: cfg.worker_slots().map_err(Error::other)?,
                running: status
                    .attempts
                    .iter()
                    .filter(|a| a.state == AttemptState::Running)
                    .count(),
            }));
        }
        Request::Submit(job) => {
            #[cfg(not(unix))]
            return Err(Error::other("compute requires Unix process groups"));
            #[cfg(unix)]
            submit(
                &mut reg,
                &path,
                &job,
                cfg.worker_slots().map_err(Error::other)?,
                &|r| runner::launch(&path, &job, r),
            )?
        }
        Request::Status(id) => receipt(&reg, &path, &id, None, None)?,
        Request::Log {
            request_id,
            generation,
            offset,
        } => receipt(
            &reg,
            &path,
            &request_id,
            generation.as_deref(),
            Some(offset),
        )?,
        Request::Cancel {
            request_id,
            generation,
        } => cancel(&mut reg, &path, &request_id, &generation)?,
    };
    Ok(Reply::Job(job))
}

pub(super) fn submit(
    reg: &mut Registry,
    path: &Path,
    job: &Job,
    slots: usize,
    launch: &dyn Fn(&Reservation) -> io::Result<()>,
) -> io::Result<Receipt> {
    job.validate()?;
    let id = attempt_id(&job.request_id)?;
    let task = job.task()?;
    if reg.get(&id).map_err(Error::other)?.is_none() {
        Checkout::remote(&job.checkout)?.verify("remote", &job.revision)?;
        let req = AdmissionRequest {
            tmux_session: id.clone(),
            attempt_id: id,
            request_id: job.request_id.clone(),
            node: worker::node_id(),
            task: task.clone(),
            memory_estimate_mb: job.memory_mb,
        };
        let verdict = admit_and_launch(reg, &req, slots, &read_mem_available_mb, &is_alive, launch)
            .map_err(Error::other)?;
        if let AdmissionOutcome::RejectedCapacity { reason } = verdict {
            return Err(Error::other(format!("rejected_capacity: {reason}")));
        }
    }
    let stored = receipt(reg, path, &job.request_id, None, None)?;
    if stored.task != task {
        return Err(Error::other(
            "request ID already belongs to another submission",
        ));
    }
    Ok(stored)
}

pub(super) fn cancel(
    reg: &mut Registry,
    path: &Path,
    id: &str,
    generation: &str,
) -> io::Result<Receipt> {
    lookup(reg, id, Some(generation))?;
    reg.request_stop(&attempt_id(id)?, generation)
        .map_err(Error::other)?;
    receipt(reg, path, id, Some(generation), None)
}

pub(super) fn lookup(
    reg: &Registry,
    id: &str,
    generation: Option<&str>,
) -> io::Result<(Attempt, Reservation)> {
    let key = attempt_id(id)?;
    let reservation = reg
        .reservation(&key)
        .map_err(Error::other)?
        .ok_or_else(|| Error::other(format!("unknown compute request {id}")))?;
    let attempt = reg
        .get(&key)
        .map_err(Error::other)?
        .ok_or_else(|| Error::other("compute attempt missing"))?;
    if attempt.request_id != id
        || attempt.tmux_session.as_deref() != Some(&key)
        || !attempt.task.starts_with("compute:")
        || reservation.generation.len() != 32
        || !reservation
            .generation
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || generation.is_some_and(|g| g != reservation.generation)
    {
        return Err(Error::other("compute request or generation mismatch"));
    }
    Ok((attempt, reservation))
}

pub(super) fn log_path(path: &Path, generation: &str) -> PathBuf {
    path.with_extension("compute")
        .join(format!("{generation}.log"))
}

pub(super) fn receipt(
    reg: &Registry,
    path: &Path,
    id: &str,
    generation: Option<&str>,
    offset: Option<u64>,
) -> io::Result<Receipt> {
    let (attempt, reservation) = lookup(reg, id, generation)?;
    let revision = attempt
        .task
        .split(':')
        .nth(1)
        .ok_or_else(|| Error::other("missing compute revision"))?
        .to_owned();
    let state = match (attempt.state, reservation.phase) {
        (AttemptState::Succeeded, _) => State::Succeeded,
        (AttemptState::Failed, _) => State::Failed,
        _ if crate::cmd::worker::reservation_liveness(&reservation) == Liveness::Stopped => {
            State::Lost
        }
        (_, ReservationPhase::Stopping) => State::Stopping,
        (_, ReservationPhase::Pending) => State::Pending,
        (_, ReservationPhase::Active) => State::Running,
        _ => return Err(Error::other("inconsistent compute reservation")),
    };
    let log_path = log_path(path, &reservation.generation);
    let log_size = match log_path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        _ if offset.is_none() => None,
        Ok(_) => return Err(Error::other("invalid compute log")),
        Err(e) if e.kind() == io::ErrorKind::NotFound && attempt.exit_code.is_none() => Some(0),
        Err(e) => return Err(e),
    };
    let log = offset
        .zip(log_size)
        .map(|(start, size)| chunk(&log_path, start, size))
        .transpose()?;
    Ok(Receipt {
        request_id: attempt.request_id,
        generation: reservation.generation,
        node: attempt.node,
        revision,
        task: attempt.task,
        state,
        exit_code: attempt.exit_code,
        result: attempt.result,
        log_size,
        log,
    })
}

fn chunk(path: &Path, offset: u64, size: u64) -> io::Result<Chunk> {
    let remaining = size
        .checked_sub(offset)
        .ok_or_else(|| Error::other("offset exceeds log size"))?;
    let count = remaining.min(LOG_CHUNK as u64);
    let mut bytes = vec![0; count as usize];
    if count > 0 {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut bytes)?;
    }
    Ok(Chunk {
        offset,
        next_offset: offset + count,
        bytes,
    })
}
