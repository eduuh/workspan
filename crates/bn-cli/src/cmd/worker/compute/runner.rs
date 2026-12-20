use super::{peer, Checkout, Job};
use crate::cmd::worker::process_liveness;
use bn_core::worker::registry::{Completion, Liveness, Registry, Reservation, ReservationPhase};
use std::fs::{self, File, OpenOptions};
use std::io::{Error, Result};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

fn new_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

pub(super) fn launch(db: &Path, job: &Job, reservation: &Reservation) -> Result<()> {
    let dir = db.with_extension("compute");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)?;
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != db.metadata()?.uid() {
        return Err(Error::other("expected a private worker compute directory"));
    }
    let log = peer::log_path(db, &reservation.generation);
    new_file(&log)?;
    // Keep user arguments out of SSH and tmux command strings, process listings and history.
    let spec = log.with_extension("request");
    let file = new_file(&spec)?;
    let result = (|| {
        serde_json::to_writer(file, job)?;
        let status = crate::proc::tmux_command(&[
            "-L",
            "orch",
            "new-session",
            "-d",
            "-s",
            &reservation.attempt_id,
            "--",
        ])
        .arg(std::env::current_exe()?)
        .args([
            "worker",
            "compute-run",
            &job.request_id,
            &reservation.generation,
        ])
        .arg(db)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()?;
        if !status.success() {
            return Err(Error::other(format!(
                "compute tmux launch failed: {status}"
            )));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(spec);
    }
    result
}

pub(super) fn run(db: &Path, id: &str, generation: &str) -> Result<i32> {
    let mut reg = Registry::open(db).map_err(Error::other)?;
    let (attempt, reservation) = peer::lookup(&reg, id, Some(generation))?;
    let key = &attempt.attempt_id;
    let log = peer::log_path(db, generation);
    let spec = log.with_extension("request");
    if !reg.claim_launch(key, generation).map_err(Error::other)? {
        if reservation.phase == ReservationPhase::Released {
            let _ = fs::remove_file(spec);
        }
        return Err(Error::other("compute launch fenced"));
    }
    let start = (|| {
        let file = File::open(&spec)?;
        fs::remove_file(spec)?;
        let job: Job = serde_json::from_reader(file)?;
        job.validate()?;
        if job.request_id != id || job.task()? != attempt.task {
            return Err(Error::other("compute payload mismatch"));
        }
        Checkout::remote(&job.checkout)?.verify("remote", &job.revision)?;
        if stopping(&reg, &reservation)? {
            return Err(Error::other("cancelled before spawn"));
        }
        let output = OpenOptions::new().append(true).open(log)?;
        Command::new(&job.command[0])
            .args(&job.command[1..])
            .current_dir(&job.checkout)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .process_group(0)
            .spawn()
    })();
    let (code, result, cleanup_complete) = match start {
        Err(e) => (1, format!("compute did not start: {e}"), true),
        Ok(mut child) => {
            let group = i64::from(child.id());
            let recorded = reg.record_process_group(key, generation, child.id());
            let (status, cancelled) = wait(&reg, &reservation, &mut child)?;
            let cleaned = group_stopped(group);
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
            let result = if !cleaned {
                "compute cleanup unconfirmed; reservation retained"
            } else if cancelled {
                "cancelled"
            } else if !matches!(recorded, Ok(true)) {
                "compute exited; process group registration failed"
            } else {
                "compute exited"
            };
            (code, result.to_owned(), cleaned)
        }
    };
    reg.complete(
        key,
        generation,
        &Completion {
            success: code == 0,
            exit_code: Some(i64::from(code)),
            result: Some(&result),
            cleanup_complete,
        },
    )
    .map_err(Error::other)?;
    Ok(code)
}

fn group_stopped(group: i64) -> bool {
    // After a group cancellation, grandchildren may briefly await reaping by init.
    for _ in 0..20 {
        match process_liveness(-group) {
            Liveness::Stopped => return true,
            Liveness::Unknown => return false,
            Liveness::Alive => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    false
}

fn stopping(reg: &Registry, reservation: &Reservation) -> Result<bool> {
    let current = reg
        .reservation(&reservation.attempt_id)
        .map_err(Error::other)?;
    Ok(!current.is_some_and(|r| {
        r.generation == reservation.generation && r.phase == ReservationPhase::Active
    }))
}

fn wait(
    reg: &Registry,
    reservation: &Reservation,
    child: &mut Child,
) -> Result<(ExitStatus, bool)> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, false));
        }
        // Only this supervisor can prove the unreaped child still owns this process group.
        // A transient registry read error is not an instruction to kill it.
        if stopping(reg, reservation).unwrap_or(false) {
            let group = i32::try_from(child.id()).map_err(Error::other)?;
            if group > 1 && bn_core::signal::send_signal(-group, libc::SIGKILL).is_ok() {
                return Ok((child.wait()?, true));
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
