//! `workspan worker` (#719, epic #707 M1) — thin CLI over the `bn_core::worker` attempt registry +
//! capacity snapshot. `status` renders the versioned payload (JSON or a human summary); `finish`
//! closes a running attempt (the tail of the fire-and-forget spawn line).

use crate::*;
use bn_core::worker::{self, registry, spawn};

pub(crate) mod compute;

/// Dispatch a `workspan worker <sub>` command. Returns the process exit code.
pub(crate) fn emit_worker(cfg: &Config, action: WorkerCmd, json: bool) -> i32 {
    match action {
        WorkerCmd::Status {
            host: None,
            request_id: None,
        } => status(json),
        WorkerCmd::Status { .. }
        | WorkerCmd::Compute(_)
        | WorkerCmd::Log { .. }
        | WorkerCmd::Cancel { .. }
        | WorkerCmd::ComputePeer
        | WorkerCmd::ComputeRun { .. } => compute::emit(cfg, action, json)
            .unwrap_or_else(|e| internal_error(json, "compute_failed", &e.to_string())),
        WorkerCmd::Finish {
            request_id,
            fail,
            exit_code,
            attempt_id,
            generation,
            cleanup_complete,
        } => match (attempt_id, generation) {
            (Some(attempt_id), Some(generation)) => finish_attempt(
                &request_id,
                &attempt_id,
                &generation,
                &registry::Completion {
                    success: !fail,
                    exit_code,
                    result: None,
                    cleanup_complete,
                },
                json,
            ),
            _ => finish(cfg, &request_id, fail, exit_code, json),
        },
        WorkerCmd::Start {
            request_id,
            attempt_id,
            task,
            repo,
            harness,
            memory_ceiling_mb,
        } => start(
            cfg,
            StartRequest {
                request_id: &request_id,
                attempt_id: &attempt_id,
                task: &task,
                repo: &repo,
                harness: &harness,
                memory_ceiling_mb,
            },
            json,
        ),
        WorkerCmd::Run {
            attempt_id,
            request_id,
            generation,
            registry,
            memory_ceiling_mb,
            command,
        } => run(
            &attempt_id,
            &request_id,
            &generation,
            &registry,
            memory_ceiling_mb,
            &command,
            json,
        ),
        WorkerCmd::Execute {
            attempt_id,
            generation,
            registry,
            command,
        } => {
            let mut reg = match registry::Registry::open(&registry) {
                Ok(reg) => reg,
                Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
            };
            match execute_reserved(&mut reg, &attempt_id, &generation, &command) {
                Ok(code) => {
                    if code != 0 {
                        report_failure(cfg, Some(i64::from(code)), json);
                    }
                    code
                }
                Err(e) => internal_error(json, "payload_failed", &e),
            }
        }
        WorkerCmd::Stop {
            attempt_id,
            generation,
        } => {
            let mut reg = open_registry(json);
            match reg.request_stop(&attempt_id, &generation) {
                Ok(changed) => {
                    if json {
                        println!(
                            "{}",
                            Envelope::success(
                                "worker",
                                serde_json::json!({
                                    "attempt_id": attempt_id, "stop_requested": changed,
                                })
                            )
                            .to_json()
                        );
                    }
                    0
                }
                Err(e) => internal_error(json, "stop_failed", &e.to_string()),
            }
        }
        WorkerCmd::Reconcile => reconcile(json),
    }
}

fn finish_attempt(
    request_id: &str,
    attempt_id: &str,
    generation: &str,
    completion: &registry::Completion<'_>,
    json: bool,
) -> i32 {
    let mut reg = open_registry(json);
    match reg.get(attempt_id) {
        Ok(Some(attempt)) if attempt.request_id == request_id => {}
        _ => {
            return internal_error(
                json,
                "attempt_mismatch",
                "attempt does not belong to request",
            )
        }
    }
    let released = match reg.complete(attempt_id, generation, completion) {
        Ok(released) => released,
        Err(e) => return internal_error(json, "finish_failed", &e.to_string()),
    };
    if json {
        println!(
            "{}",
            Envelope::success(
                "worker",
                serde_json::json!({
                    "attempt_id": attempt_id,
                    "request_id": request_id,
                    "released": released,
                })
            )
            .to_json()
        );
    }
    0
}

/// Open the worker-local registry, or fail with the stable envelope on error.
fn open_registry(json: bool) -> registry::Registry {
    match registry::Registry::open(&worker::registry_path()) {
        Ok(reg) => reg,
        Err(e) => fail_json(json, "worker", "registry_open_failed", &e.to_string()),
    }
}

/// The volume the disk figure is measured on: the current worktree (repo root if resolvable, else
/// cwd). Best-effort — capacity is fail-open, so a bad path just yields `disk_avail_mb: null`.
fn worktree_root() -> std::path::PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    crate::git::git_capture(&["rev-parse", "--show-toplevel"], Some(&cwd), true)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or(cwd)
}

fn status(json: bool) -> i32 {
    let reg = open_registry(json);
    // Load config so the node advertises its skills/harnesses, not just os+arch — that
    // advertisement is the only way a remote node's capabilities reach placement.
    let cfg = Config::load();
    let st = match worker::status::build(&reg, &worktree_root(), Some(&cfg)) {
        Ok(st) => st,
        Err(e) => fail_json(json, "worker", "status_failed", &e.to_string()),
    };
    if json {
        let data = serde_json::to_value(&st).unwrap_or(serde_json::Value::Null);
        println!("{}", Envelope::success("worker", data).to_json());
    } else {
        print_status_human(&st);
    }
    0
}

fn print_status_human(st: &worker::WorkerStatus) {
    println!(
        "worker {} [{}] — {:?} (schema v{})",
        st.node.node_id,
        st.node.labels.join(", "),
        st.node.status,
        st.schema_version
    );
    let c = &st.capacity;
    let mb = |v: Option<u64>| v.map(|n| format!("{n}MB")).unwrap_or_else(|| "?".into());
    println!(
        "  capacity: mem {}/{} avail, swap {}/{} free, load1 {}, nproc {}, disk {} free",
        mb(c.mem_available_mb),
        mb(c.mem_total_mb),
        mb(c.swap_free_mb),
        mb(c.swap_total_mb),
        c.loadavg1
            .map(|l| format!("{l:.2}"))
            .unwrap_or_else(|| "?".into()),
        c.nproc,
        mb(c.disk_avail_mb),
    );
    if st.attempts.is_empty() {
        println!("  attempts: (none)");
    } else {
        println!("  attempts:");
        for a in &st.attempts {
            println!(
                "    {} {} [{}] task={} node={} ({})",
                a.state, a.attempt_id, a.request_id, a.task, a.node, a.updated_ts
            );
        }
    }
}

fn finish(
    cfg: &Config,
    request_id: &str,
    fail_flag: bool,
    exit_code: Option<i64>,
    json: bool,
) -> i32 {
    let reg = open_registry(json);
    let attempts = match reg.by_request(request_id) {
        Ok(a) => a,
        Err(e) => fail_json(json, "worker", "lookup_failed", &e.to_string()),
    };
    // Finish the most-recent RUNNING attempt for this request (list is newest-first).
    let Some(target) = attempts
        .into_iter()
        .find(|a| a.state == registry::AttemptState::Running)
    else {
        fail_json(
            json,
            "worker",
            "no_running_attempt",
            &format!("no RUNNING attempt for request {request_id}"),
        );
    };
    let success = !fail_flag;
    if let Err(e) = reg.finish(&target.attempt_id, success, exit_code, None) {
        fail_json(json, "worker", "finish_failed", &e.to_string());
    }
    if fail_flag {
        report_failure(cfg, exit_code, json);
    }
    let final_state = if success { "SUCCEEDED" } else { "FAILED" };
    if json {
        let data = serde_json::json!({
            "attempt_id": target.attempt_id,
            "request_id": request_id,
            "state": final_state,
            "exit_code": exit_code,
        });
        println!("{}", Envelope::success("worker", data).to_json());
    } else {
        println!("worker: attempt {} → {final_state}", target.attempt_id);
    }
    0
}

fn report_failure(cfg: &Config, exit_code: Option<i64>, json: bool) {
    if let Some(ctx) = target_ctx(cfg, None, None) {
        let summary = exit_code.map_or_else(
            || "worker process failed".to_string(),
            |code| format!("worker process failed with exit code {code}"),
        );
        append_inherited_worker_event(
            cfg,
            &ctx,
            bn_core::controller::ControllerWorkerEventType::Failed,
            &summary,
            None,
        )
        .unwrap_or_else(|e| fail_json(json, "worker", "controller_event_failed", &e.to_string()));
    }
}

/// The conventional `tmux -L orch` session an attempt's agent runs under — the attempt's liveness
/// domain. Kept in one place so admission (record) and the probe (check) agree.
fn agent_session(request_id: &str) -> String {
    format!("agent-{request_id}")
}

/// Read `MemAvailable` (MB) from `/proc/meminfo`. `None` off Linux or when unreadable — admission
/// then fails open on the memory gate (matching workspan's other guards).
fn read_mem_available_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/meminfo").ok()?;
        bn_core::machine::parse_meminfo(&s).available_mb
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Liveness probe for a reservation: alive if its `tmux -L orch` session still exists, else if its
/// pid is still running (`kill -0`). Either signal being live keeps the attempt live; both
/// unreadable/absent ⇒ dead (self-heal reclaims the slot).
fn is_alive(tmux_session: Option<&str>, pid: Option<i64>) -> bool {
    if let Some(sess) = tmux_session {
        if tmux_has_session(sess) {
            return true;
        }
    }
    if let Some(pid) = pid {
        if pid > 0 && process_alive(pid) {
            return true;
        }
    }
    false
}

fn tmux_has_session(session: &str) -> bool {
    bn_core::tmux::tmux_ok(&["-L", "orch", "has-session", "-t", session])
}

fn process_alive(pid: i64) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether `systemd-run` is on PATH (so [`spawn::wrap`] can prefer the cgroup scope over the
/// `ulimit -v` fallback).
fn has_systemd_run() -> bool {
    std::process::Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect", "--", "true"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn worker_dispatch_argv(
    executable: &std::path::Path,
    repo: &str,
    task: &str,
    harness: &str,
) -> Vec<String> {
    let mut argv = vec![executable.to_string_lossy().into_owned()];
    argv.extend(
        crate::cmd::dispatch::DispatchInvocation::new(task, repo, harness)
            .verify(true)
            .yolo(true)
            .json(true)
            .args(),
    );
    argv
}

fn worker_monitor_argv(
    executable: &std::path::Path,
    attempt_id: &str,
    request_id: &str,
    memory_ceiling_mb: u64,
    dispatch_argv: &[String],
    reservation: &registry::Reservation,
    registry_path: &std::path::Path,
) -> Vec<String> {
    let mut argv = vec![
        executable.to_string_lossy().into_owned(),
        "worker".to_string(),
        "run".to_string(),
        "--attempt-id".to_string(),
        attempt_id.to_string(),
        "--request-id".to_string(),
        request_id.to_string(),
        "--generation".to_string(),
        reservation.generation.clone(),
        "--registry".to_string(),
        registry_path.to_string_lossy().into_owned(),
        "--memory-ceiling-mb".to_string(),
        memory_ceiling_mb.to_string(),
        "--".to_string(),
    ];
    argv.extend_from_slice(dispatch_argv);
    argv
}

fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_./:@%+=".contains(&b))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\"'\"'"))
}

fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn launch_tmux_session(session: &str, argv: &[String]) -> std::io::Result<()> {
    let mut command =
        crate::proc::tmux_command(&["-L", "orch", "new-session", "-d", "-s", session]);
    let status = command.arg(shell_join(argv)).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "tmux exited with status {status}"
        )))
    }
}

fn admit_and_launch(
    reg: &mut registry::Registry,
    req: &registry::AdmissionRequest,
    slots: usize,
    read_memory: &dyn Fn() -> Option<u64>,
    alive: &dyn Fn(Option<&str>, Option<i64>) -> bool,
    launch: &dyn Fn(&registry::Reservation) -> std::io::Result<()>,
) -> Result<registry::AdmissionOutcome, String> {
    let outcome = reg
        .admit_with_recovery(req, slots, read_memory, alive, &reservation_liveness)
        .map_err(|e| e.to_string())?;
    if outcome == registry::AdmissionOutcome::Accepted {
        let reservation = reg
            .reservation(&req.attempt_id)
            .map_err(|e| e.to_string())?
            .ok_or("admitted reservation missing")?;
        if let Err(e) = launch(&reservation) {
            let msg = format!("launch failed: {e}");
            reg.request_stop(&req.attempt_id, &reservation.generation)
                .map_err(|finish_err| format!("{msg}; registry finish failed: {finish_err}"))?;
            return Err(msg);
        }
    }
    Ok(outcome)
}

fn dispatch_agent_launched(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|value| {
            value
                .get("data")
                .and_then(|data| data.get("agent_launched"))
                .and_then(|launched| launched.as_bool())
        })
        .unwrap_or(false)
}

/// `workspan worker start` — atomic, worker-authoritative admission (#720). Exit codes: 0 accepted or
/// already_exists, 1 rejected_capacity, 2 internal error.
struct StartRequest<'a> {
    request_id: &'a str,
    attempt_id: &'a str,
    task: &'a str,
    repo: &'a str,
    harness: &'a str,
    memory_ceiling_mb: u64,
}

fn start(cfg: &Config, request: StartRequest<'_>, json: bool) -> i32 {
    let StartRequest {
        request_id,
        attempt_id,
        task,
        repo,
        harness,
        memory_ceiling_mb,
    } = request;
    let slots = match cfg.worker_slots() {
        Ok(slots) => slots,
        Err(e) => return internal_error(json, "invalid_worker_slots", e),
    };
    let registry_path = worker::registry_path();
    let mut reg = match registry::Registry::open(&registry_path) {
        Ok(reg) => reg,
        Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
    };
    let req = registry::AdmissionRequest {
        attempt_id: attempt_id.to_string(),
        request_id: request_id.to_string(),
        task: task.to_string(),
        node: worker::node_id(),
        memory_estimate_mb: memory_ceiling_mb,
        tmux_session: agent_session(request_id),
    };
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(e) => return internal_error(json, "current_exe_failed", &e.to_string()),
    };
    let dispatch_argv = worker_dispatch_argv(&executable, repo, task, harness);
    let outcome = match admit_and_launch(
        &mut reg,
        &req,
        slots,
        &read_mem_available_mb,
        &is_alive,
        &|reservation| {
            let argv = worker_monitor_argv(
                &executable,
                attempt_id,
                request_id,
                memory_ceiling_mb,
                &dispatch_argv,
                reservation,
                &registry_path,
            );
            launch_tmux_session(&req.tmux_session, &argv)
        },
    ) {
        Ok(o) => o,
        Err(e) => return internal_error(json, "start_failed", &e),
    };

    let (verdict, code) = match &outcome {
        registry::AdmissionOutcome::Accepted => ("accepted", 0),
        registry::AdmissionOutcome::AlreadyExists => ("already_exists", 0),
        registry::AdmissionOutcome::RejectedCapacity { .. } => ("rejected_capacity", 1),
    };
    let reason = match &outcome {
        registry::AdmissionOutcome::RejectedCapacity { reason } => Some(reason.clone()),
        _ => None,
    };
    // The cgroup-cap wrapper the caller should launch the agent under (accepted only).
    let cap = spawn::MemoryCap::from_estimate_mb(memory_ceiling_mb);

    if json {
        let mut data = serde_json::json!({
            "verdict": verdict,
            "request_id": request_id,
            "attempt_id": attempt_id,
            "tmux_session": agent_session(request_id),
            "memory_ceiling_mb": memory_ceiling_mb,
        });
        match reg.reservation(attempt_id) {
            Ok(Some(reservation)) => data["generation"] = reservation.generation.into(),
            Ok(None) => {}
            Err(e) => return internal_error(json, "reservation_lookup_failed", &e.to_string()),
        }
        if let Some(r) = &reason {
            data["reason"] = serde_json::Value::String(r.clone());
        }
        if matches!(outcome, registry::AdmissionOutcome::Accepted) {
            data["memory_cap"] = serde_json::json!({
                "hard_mb": cap.hard_mb,
                "soft_mb": cap.soft_mb,
                "systemd_run": has_systemd_run(),
            });
        }
        println!("{}", Envelope::success("worker", data).to_json());
    } else {
        match &reason {
            Some(r) => println!("worker start: {verdict} — {r}"),
            None => println!("worker start: {verdict} (attempt {attempt_id})"),
        }
    }
    code
}

fn run(
    attempt_id: &str,
    request_id: &str,
    generation: &str,
    registry_path: &std::path::Path,
    memory_ceiling_mb: u64,
    command: &[String],
    json: bool,
) -> i32 {
    let Some((program, args)) = command.split_first() else {
        return internal_error(json, "missing_command", "worker run requires a command");
    };
    let reg = match registry::Registry::open(registry_path) {
        Ok(reg) => reg,
        Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
    };
    match (reg.get(attempt_id), reg.reservation(attempt_id)) {
        (Ok(Some(attempt)), Ok(Some(reservation)))
            if attempt.request_id == request_id
                && reservation.generation == generation
                && reservation.memory_estimate_mb == Some(memory_ceiling_mb) => {}
        _ => return internal_error(json, "reservation_mismatch", "monitor reservation mismatch"),
    }
    match reg.monitor_started(attempt_id, generation) {
        Ok(true) => {}
        Ok(false) => {
            return internal_error(json, "launch_fenced", "reservation is no longer pending")
        }
        Err(e) => return internal_error(json, "launch_claim_failed", &e.to_string()),
    }
    let output = std::process::Command::new(program)
        .args(args)
        .env("BN_AGENT_MEMORY_CEILING_MB", memory_ceiling_mb.to_string())
        .env("BN_WORKER_REQUEST_ID", request_id)
        .env("BN_WORKER_ATTEMPT_ID", attempt_id)
        .env("BN_WORKER_GENERATION", generation)
        .env("BN_WORKER_DB", registry_path)
        .output();
    match output {
        Ok(output) if output.status.success() && dispatch_agent_launched(&output.stdout) => {}
        Ok(output) => {
            let code = output.status.code().filter(|code| *code != 0).unwrap_or(1);
            let mut reg = match registry::Registry::open(registry_path) {
                Ok(reg) => reg,
                Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
            };
            if let Err(e) = reg.request_stop(attempt_id, generation) {
                return internal_error(json, "finish_failed", &e.to_string());
            }
            return code;
        }
        Err(e) => {
            let mut reg = match registry::Registry::open(registry_path) {
                Ok(reg) => reg,
                Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
            };
            if let Err(finish_err) = reg.request_stop(attempt_id, generation) {
                return internal_error(
                    json,
                    "dispatch_start_and_finish_failed",
                    &format!("{e}; {finish_err}"),
                );
            }
            return internal_error(json, "dispatch_start_failed", &e.to_string());
        }
    }

    loop {
        let reg = match registry::Registry::open(registry_path) {
            Ok(reg) => reg,
            Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
        };
        match reg.get(attempt_id) {
            Ok(Some(attempt)) => match attempt.state {
                registry::AttemptState::Running => {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                registry::AttemptState::Succeeded => return 0,
                registry::AttemptState::Failed => {
                    return attempt
                        .exit_code
                        .and_then(|code| i32::try_from(code).ok())
                        .unwrap_or(1);
                }
                registry::AttemptState::Queued => {
                    return internal_error(
                        json,
                        "illegal_attempt_state",
                        "worker monitor found a QUEUED attempt",
                    );
                }
            },
            Ok(None) => {
                return internal_error(
                    json,
                    "attempt_missing",
                    "worker monitor attempt disappeared",
                );
            }
            Err(e) => return internal_error(json, "attempt_lookup_failed", &e.to_string()),
        }
    }
}

fn execute_reserved(
    reg: &mut registry::Registry,
    attempt_id: &str,
    generation: &str,
    command: &[String],
) -> Result<i32, String> {
    if !reg
        .claim_launch(attempt_id, generation)
        .map_err(|e| e.to_string())?
    {
        return Err("launch fenced: reservation is no longer pending".into());
    }
    let mut previous_foreground = None;
    let spawned = (|| {
        let Some((program, args)) = command.split_first() else {
            return Err("worker execute requires a command".into());
        };
        let mut command = std::process::Command::new(program);
        command.args(args);
        previous_foreground = prepare_payload_terminal(&mut command).map_err(|e| e.to_string())?;
        command.spawn().map_err(|e| e.to_string())
    })();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let restored = restore_payload_terminal(previous_foreground);
            reg.complete(
                attempt_id,
                generation,
                &registry::Completion {
                    success: false,
                    exit_code: None,
                    result: Some(&format!("payload did not spawn: {e}")),
                    cleanup_complete: true,
                },
            )
            .map_err(|e| e.to_string())?;
            restored.map_err(|e| e.to_string())?;
            return Err(e);
        }
    };
    let group = i64::from(child.id());
    let recorded = reg.record_process_group(attempt_id, generation, child.id());
    let status = child.wait();
    let restored = restore_payload_terminal(previous_foreground);
    let cleanup_complete = process_liveness(-group) == registry::Liveness::Stopped;
    let code = status.as_ref().ok().and_then(|s| s.code()).unwrap_or(1);
    reg.complete(
        attempt_id,
        generation,
        &registry::Completion {
            success: status.as_ref().is_ok_and(|s| s.success()),
            exit_code: Some(i64::from(code)),
            result: Some(if cleanup_complete {
                "worker payload exited"
            } else {
                "payload cleanup unconfirmed"
            }),
            cleanup_complete,
        },
    )
    .map_err(|e| e.to_string())?;
    recorded.map_err(|e| e.to_string())?;
    status.map_err(|e| e.to_string())?;
    restored.map_err(|e| e.to_string())?;
    if !cleanup_complete {
        return Err("payload cleanup unconfirmed; reservation retained".into());
    }
    Ok(code)
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "interactive payloads need their owned process group to retain foreground tty access"
)]
fn prepare_payload_terminal(command: &mut std::process::Command) -> std::io::Result<Option<i32>> {
    use std::io::IsTerminal;
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let previous = unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) };
    if previous < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // The child grants the tty before exec, so it cannot race its first read into SIGTTIN.
    unsafe {
        command.pre_exec(|| set_terminal_foreground(libc::getpid()));
    }
    Ok(Some(previous))
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "tcsetpgrp with SIGTTOU masked is required for a background supervisor to restore its tty"
)]
fn set_terminal_foreground(group: i32) -> std::io::Result<()> {
    unsafe {
        let mut blocked: libc::sigset_t = std::mem::zeroed();
        let mut previous: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut blocked);
        libc::sigaddset(&mut blocked, libc::SIGTTOU);
        if libc::sigprocmask(libc::SIG_BLOCK, &blocked, &mut previous) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let result = if libc::tcsetpgrp(libc::STDIN_FILENO, group) == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        };
        if libc::sigprocmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        result
    }
}

#[cfg(not(unix))]
fn prepare_payload_terminal(_command: &mut std::process::Command) -> std::io::Result<Option<i32>> {
    Ok(None)
}

fn restore_payload_terminal(previous: Option<i32>) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Some(group) = previous {
        return set_terminal_foreground(group);
    }
    let _ = previous;
    Ok(())
}

fn process_liveness(pid: i64) -> registry::Liveness {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else {
            return registry::Liveness::Unknown;
        };
        if pid == 0 || pid == -1 {
            return registry::Liveness::Unknown;
        }
        match bn_core::signal::send_signal(pid, 0) {
            Ok(()) => registry::Liveness::Alive,
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => registry::Liveness::Stopped,
            Err(_) => registry::Liveness::Unknown,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        registry::Liveness::Unknown
    }
}

fn reservation_liveness(reservation: &registry::Reservation) -> registry::Liveness {
    use registry::{Liveness, ReservationPhase};
    if reservation.phase == ReservationPhase::Legacy {
        return Liveness::Unknown;
    }
    match reservation.owner_pid.map(process_liveness) {
        Some(Liveness::Stopped) => {}
        Some(other) => return other,
        None => return Liveness::Unknown,
    }
    if reservation.phase == ReservationPhase::Pending {
        let Some(session) = reservation.tmux_session.as_deref() else {
            return Liveness::Unknown;
        };
        return match crate::proc::tmux_command(&["-L", "orch", "has-session", "-t", session])
            .env("LC_ALL", "C")
            .output()
        {
            Ok(output) => session_liveness(
                output.status.code(),
                &String::from_utf8_lossy(&output.stderr),
            ),
            Err(_) => Liveness::Unknown,
        };
    }
    reservation
        .process_group_id
        .map_or(Liveness::Unknown, |group| {
            group
                .checked_neg()
                .map_or(Liveness::Unknown, process_liveness)
        })
}

fn session_liveness(code: Option<i32>, stderr: &str) -> registry::Liveness {
    match code {
        Some(0) => registry::Liveness::Alive,
        Some(1)
            if stderr.contains("can't find session:")
                || stderr.contains("no server running on")
                || stderr.contains("No such file or directory") =>
        {
            registry::Liveness::Stopped
        }
        _ => registry::Liveness::Unknown,
    }
}

/// `workspan worker reconcile` — clear orphaned RUNNING reservations (dead tmux session/pid).
fn reconcile(json: bool) -> i32 {
    let mut reg = match registry::Registry::open(&worker::registry_path()) {
        Ok(reg) => reg,
        Err(e) => return internal_error(json, "registry_open_failed", &e.to_string()),
    };
    let mut cleared = match reg.reconcile(&is_alive) {
        Ok(c) => c,
        Err(e) => return internal_error(json, "reconcile_failed", &e.to_string()),
    };
    match reg.reconcile_reservations(&reservation_liveness) {
        Ok(mut reservations) => cleared.append(&mut reservations),
        Err(e) => return internal_error(json, "reconcile_failed", &e.to_string()),
    }
    if json {
        let data = serde_json::json!({ "cleared": cleared, "count": cleared.len() });
        println!("{}", Envelope::success("worker", data).to_json());
    } else if cleared.is_empty() {
        println!("worker reconcile: no orphaned attempts");
    } else {
        println!(
            "worker reconcile: cleared {} orphaned attempt(s):",
            cleared.len()
        );
        for id in &cleared {
            println!("  {id}");
        }
    }
    0
}

/// Emit the failure envelope (or a stderr line) and return exit code 2 (internal error) — distinct
/// from `rejected_capacity`'s exit 1, per the `workspan worker start` contract.
fn internal_error(json: bool, code: &str, msg: &str) -> i32 {
    if json {
        println!(
            "{}",
            bn_core::render::Envelope::failure("worker", code, msg).to_json()
        );
    } else {
        eprintln!("{msg}");
    }
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: &str) -> registry::AdmissionRequest {
        registry::AdmissionRequest {
            attempt_id: id.into(),
            request_id: format!("request-{id}"),
            task: "test".into(),
            node: "worker".into(),
            memory_estimate_mb: 2000,
            tmux_session: format!("session-{id}"),
        }
    }

    #[test]
    fn admission_rejection_never_launches_and_launch_failure_fences_late_payloads() {
        let mut reg = registry::Registry::open_in_memory().unwrap();
        let first = request("first");
        let seen = std::cell::RefCell::new(Vec::new());
        let launch = |reservation: &registry::Reservation| {
            seen.borrow_mut().push((
                reservation.attempt_id.clone(),
                reservation.memory_estimate_mb,
            ));
            Ok(())
        };
        assert_eq!(
            admit_and_launch(&mut reg, &first, 2, &|| Some(4096), &|_, _| false, &launch).unwrap(),
            registry::AdmissionOutcome::Accepted
        );
        assert!(matches!(
            admit_and_launch(
                &mut reg,
                &request("second"),
                2,
                &|| Some(4096),
                &|_, _| false,
                &launch
            )
            .unwrap(),
            registry::AdmissionOutcome::RejectedCapacity { .. }
        ));
        assert_eq!(*seen.borrow(), [("first".into(), Some(2000))]);
        let reservation = reg.reservation("first").unwrap().unwrap();
        let argv = worker_monitor_argv(
            std::path::Path::new("/worker"),
            "first",
            "request-first",
            2000,
            &["dispatch".into()],
            &reservation,
            std::path::Path::new("/isolated registry"),
        );
        assert!(argv
            .windows(2)
            .any(|p| p == ["--memory-ceiling-mb", "2000"]));
        assert!(argv
            .windows(2)
            .any(|p| p == ["--generation", &reservation.generation]));
        assert!(argv
            .windows(2)
            .any(|p| p == ["--registry", "/isolated registry"]));
        reg.request_stop("first", &reservation.generation).unwrap();
        assert!(admit_and_launch(
            &mut reg,
            &request("failed"),
            1,
            &|| Some(4096),
            &|_, _| false,
            &|_| Err(std::io::Error::other("no session created")),
        )
        .is_err());
        let failed = reg.reservation("failed").unwrap().unwrap();
        assert!(!reg.claim_launch("failed", &failed.generation).unwrap());
        assert_eq!(failed.phase, registry::ReservationPhase::Released);
    }

    #[test]
    #[cfg(unix)]
    fn final_payload_boundary_rejects_fenced_generation_and_completes_exact_attempt() {
        let temp = tempfile::tempdir_in(".").unwrap();
        let mut reg = registry::Registry::open(&temp.path().join("registry.db")).unwrap();
        let req = request("payload");
        reg.admit(&req, &|| Some(8000), &|_, _| false).unwrap();
        let reservation = reg.reservation("payload").unwrap().unwrap();
        reg.request_stop("payload", &reservation.generation)
            .unwrap();
        let output = temp.path().join("must-not-exist");
        let command = vec!["/usr/bin/touch".into(), output.display().to_string()];
        assert!(execute_reserved(&mut reg, "payload", &reservation.generation, &command).is_err());
        assert!(!output.exists());

        reg.admit(&request("next"), &|| Some(8000), &|_, _| false)
            .unwrap();
        let next = reg.reservation("next").unwrap().unwrap();
        assert_eq!(
            execute_reserved(
                &mut reg,
                "next",
                &next.generation,
                &["/usr/bin/false".into()]
            )
            .unwrap(),
            1,
        );
        assert_eq!(reg.get("next").unwrap().unwrap().exit_code, Some(1));
        assert_eq!(
            reg.reservation("next").unwrap().unwrap().phase,
            registry::ReservationPhase::Released
        );
        assert!(execute_reserved(&mut reg, "next", &next.generation, &command).is_err());
        assert!(!output.exists());
    }

    #[test]
    #[cfg(unix)]
    fn preparation_failure_releases_its_claim_without_releasing_another_owner() {
        let temp = tempfile::tempdir().unwrap();
        let mut reg = registry::Registry::open_in_memory().unwrap();
        reg.admit(&request("unprepared"), &|| Some(8000), &|_, _| false)
            .unwrap();
        let first = reg.reservation("unprepared").unwrap().unwrap();
        assert!(execute_reserved(&mut reg, "unprepared", &first.generation, &[]).is_err());
        assert_eq!(
            reg.get("unprepared").unwrap().unwrap().state,
            registry::AttemptState::Failed
        );
        assert_eq!(
            reg.admit(&request("next"), &|| Some(8000), &|_, _| false)
                .unwrap(),
            registry::AdmissionOutcome::Accepted,
        );
        let next = reg.reservation("next").unwrap().unwrap();
        assert!(execute_reserved(&mut reg, "next", &first.generation, &[]).is_err());
        assert_eq!(
            reg.reservation("next").unwrap().unwrap().phase,
            registry::ReservationPhase::Pending
        );
        assert!(reg.claim_launch("next", &next.generation).unwrap());
        assert!(execute_reserved(&mut reg, "next", &next.generation, &[]).is_err());
        assert_eq!(
            reg.reservation("next").unwrap().unwrap().phase,
            registry::ReservationPhase::Active
        );
        let output = temp.path().join("must-not-exist");
        let command = vec![
            "sh".into(),
            "-c".into(),
            format!("touch '{}'", output.display()),
        ];
        assert!(execute_reserved(&mut reg, "next", &next.generation, &command).is_err());
        assert!(!output.exists());
        assert!(matches!(
            reg.admit(&request("blocked"), &|| Some(8000), &|_, _| false)
                .unwrap(),
            registry::AdmissionOutcome::RejectedCapacity { .. },
        ));
    }

    #[test]
    fn monitor_dispatch_failure_fences_pending_payload_and_returns_failure() {
        let temp = tempfile::tempdir_in(".").unwrap();
        let path = temp.path().join("registry.db");
        let mut reg = registry::Registry::open(&path).unwrap();
        let req = request("monitor");
        reg.admit(&req, &|| Some(8000), &|_, _| false).unwrap();
        let reservation = reg.reservation("monitor").unwrap().unwrap();
        assert_eq!(
            run(
                "monitor",
                &req.request_id,
                &reservation.generation,
                &path,
                2000,
                &["/usr/bin/printf".into(), "{}".into()],
                false,
            ),
            1
        );
        assert!(!reg
            .claim_launch("monitor", &reservation.generation)
            .unwrap());
        assert_eq!(
            reg.get("monitor").unwrap().unwrap().state,
            registry::AttemptState::Failed
        );
    }

    #[test]
    fn pending_recovery_distinguishes_session_absence_from_probe_failure() {
        assert_eq!(
            session_liveness(Some(1), "can't find session: old"),
            registry::Liveness::Stopped
        );
        assert_eq!(
            session_liveness(Some(1), "error connecting to socket (Permission denied)"),
            registry::Liveness::Unknown
        );
    }
}
