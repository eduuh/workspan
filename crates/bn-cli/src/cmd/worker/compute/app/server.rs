use super::{validate, Operation, State, Status};
use crate::cmd::worker::compute::{attempt_id, peer, runner, Checkout, Job};
use crate::Config;
use bn_core::flock::{self, FlockOutcome, LockGuard};
use bn_core::worker::registry::{Registry, ReservationPhase};
use bn_wt::wt_pool::{self, SlotRelease};
use netstat2::{get_sockets_info, AddressFamilyFlags, ProtocolFlags, ProtocolSocketInfo, TcpState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Error, Result};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
struct Lease {
    id: String,
    checkout: PathBuf,
    ports: Vec<u16>,
}

impl Lease {
    fn release(&self, cfg: &Config, record: &Path) -> Result<()> {
        match wt_pool::release_app_slot(cfg, &self.checkout, &self.id) {
            SlotRelease::Returned { .. } | SlotRelease::NotLeased { .. } => fs::remove_file(record),
            other => Err(Error::other(
                other
                    .message()
                    .unwrap_or_else(|| "app slot not released".into()),
            )),
        }
    }
}

fn launch(
    cfg: &Config,
    db: &Path,
    reg: &mut Registry,
    repo: &str,
    record: &Path,
    ports: Vec<u16>,
    id: String,
) -> Result<Lease> {
    validate(&ports)?;
    if !id.starts_with("app-") || reg.get(&attempt_id(&id)?).map_err(Error::other)?.is_some() {
        return Err(Error::other(
            "invalid or previously submitted app request ID",
        ));
    }
    for &port in &ports {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|e| Error::other(format!("remote port {port} is unavailable: {e}")))?;
    }
    let slots = cfg.worker_slots().map_err(Error::other)?;
    let mut tmp = tempfile::NamedTempFile::new_in(
        record
            .parent()
            .ok_or_else(|| Error::other("invalid app directory"))?,
    )?;
    let checkout = wt_pool::lease_for_app(cfg, repo, &id).ok_or_else(|| {
        Error::other("no available app slot; check for an existing remote-app lease")
    })?;
    let lease = Lease {
        id,
        checkout,
        ports,
    };
    let result = (|| {
        serde_json::to_writer(&mut tmp, &lease)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(record).map_err(|e| e.error)?;
        let checkout = Checkout::remote(&lease.checkout)?;
        let job = Job {
            request_id: lease.id.clone(),
            checkout: lease.checkout.clone(),
            revision: checkout.revision,
            memory_mb: 512,
            command: vec![
                std::env::current_exe()?.to_string_lossy().into_owned(),
                "build".into(),
                "start".into(),
            ],
        };
        peer::submit(reg, db, &job, slots, &|r| runner::launch(db, &job, r))?;
        Ok::<_, Error>(())
    })();
    if let Err(e) = result {
        // An ambiguous launch keeps its slot. Only an absent attempt is safe to undo here.
        if reg.get(&attempt_id(&lease.id)?).is_ok_and(|a| a.is_none()) {
            match wt_pool::release_app_slot(cfg, &lease.checkout, &lease.id) {
                SlotRelease::Returned { .. } | SlotRelease::NotLeased { .. } => {
                    if fs::read(record).is_ok_and(|bytes| {
                        serde_json::from_slice::<Lease>(&bytes).is_ok_and(|l| l.id == lease.id)
                    }) {
                        fs::remove_file(record)?;
                    }
                }
                _ => {
                    return Err(Error::other(format!(
                        "{e}; app checkout retained at {}",
                        lease.checkout.display()
                    )))
                }
            }
        }
        return Err(e);
    }
    Ok(lease)
}

// A successful TCP connect alone would accept an unrelated listener. Require a
// process in this worker's group and an explicitly loopback-only socket.
fn ready(group: i64, ports: &[u16]) -> Result<Vec<u16>> {
    let ps = std::process::Command::new("ps")
        .args(["-eo", "pid=,pgid="])
        .output()?;
    if !ps.status.success() {
        return Err(Error::other("cannot verify app processes"));
    }
    let members: BTreeSet<u32> = String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            (fields.next()?.parse::<i64>().ok()? == group).then_some(pid)
        })
        .collect();
    let sockets = get_sockets_info(AddressFamilyFlags::IPV4, ProtocolFlags::TCP)
        .map_err(|_| Error::other("cannot verify app listeners"))?;
    let mut owned = BTreeSet::new();
    for socket in sockets {
        let ProtocolSocketInfo::Tcp(tcp) = socket.protocol_socket_info else {
            continue;
        };
        if tcp.state != TcpState::Listen || !ports.contains(&tcp.local_port) {
            continue;
        }
        if socket.associated_pids.iter().any(|p| members.contains(p)) {
            if tcp.local_addr != Ipv4Addr::LOCALHOST {
                return Err(Error::other(format!(
                    "app port {} is not restricted to 127.0.0.1",
                    tcp.local_port
                )));
            }
            owned.insert(tcp.local_port);
        }
    }
    Ok(owned.into_iter().collect())
}

pub(in crate::cmd::worker::compute) fn handle(
    cfg: &Config,
    db: &Path,
    reg: &mut Registry,
    op: Operation,
) -> Result<Option<Status>> {
    let repo = match &op {
        Operation::Start { repo, .. }
        | Operation::Stop { repo, .. }
        | Operation::Status { repo } => repo.clone(),
    };
    if !crate::cmd::machine::fleet::valid_repo(&repo) {
        return Err(Error::other("invalid app repository"));
    }
    let record = db.with_extension("apps").join(format!("{repo}.json"));
    let file = flock::open_lock_file(&record.with_extension("lock")).map_err(Error::other)?;
    let _guard = match flock::lock(&file) {
        FlockOutcome::Acquired => LockGuard::new(file),
        _ => return Err(Error::other("app lock unavailable")),
    };
    let lease: Lease = match File::open(&record) {
        Ok(file) => serde_json::from_reader(file)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let Operation::Start {
                ref ports,
                ref request_id,
                ..
            } = op
            else {
                return Ok(None);
            };
            launch(
                cfg,
                db,
                reg,
                &repo,
                &record,
                ports.clone(),
                request_id.clone(),
            )?
        }
        Err(e) => return Err(e),
    };
    if let Operation::Start { ports, .. } = &op {
        if ports != &lease.ports {
            return Err(Error::other(
                "stop the existing app before changing its ports",
            ));
        }
    }
    let (_, reservation) = peer::lookup(reg, &lease.id, None)?;
    let generation = reservation.generation;
    if let Operation::Stop {
        generation: requested,
        ..
    } = op
    {
        if requested != generation {
            return Err(Error::other("app generation changed; inspect status first"));
        }
        if reservation.phase != ReservationPhase::Released {
            peer::cancel(reg, db, &lease.id, &generation)?;
            let until = Instant::now() + Duration::from_secs(5);
            while peer::lookup(reg, &lease.id, Some(&generation))?.1.phase
                != ReservationPhase::Released
            {
                if Instant::now() >= until {
                    return Err(Error::other("app termination unconfirmed; slot retained"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        lease.release(cfg, &record)?;
        return Ok(None);
    }
    let receipt = peer::receipt(reg, db, &lease.id, Some(&generation), None)?;
    // A failed listener check prevents forwarding but must not prevent a fenced stop.
    let (listening, issue) = match reservation.process_group_id {
        Some(group) if group > 1 && receipt.state == State::Running => {
            match ready(group, &lease.ports) {
                Ok(ports) => (ports, None),
                Err(e) => (Vec::new(), Some(e.to_string())),
            }
        }
        _ => (Vec::new(), None),
    };
    Ok(Some(Status {
        repo,
        request_id: lease.id,
        generation,
        revision: receipt.revision,
        state: receipt.state,
        exit_code: receipt.exit_code,
        ports: lease.ports,
        ready: listening,
        issue,
    }))
}
