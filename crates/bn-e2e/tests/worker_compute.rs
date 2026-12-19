#![cfg(unix)]

use anyhow::{ensure, Context, Result};
use bn_core::test_support::{env_lock, EnvGuard};
use bn_core::worker::registry::Registry;
use bn_e2e::{proof, Sandbox};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

const ID: &str = "build-42";
const WAIT: Duration = Duration::from_secs(10);

fn peer(sb: &Sandbox, request: &Value) -> Result<Value> {
    let run = sb.bn_stdin(["worker", "compute-v1"], &request.to_string())?;
    let reply: std::result::Result<Value, String> =
        serde_json::from_str(&run.expect_success()?.stdout).with_context(|| run.output())?;
    let mut data = reply.map_err(anyhow::Error::msg)?;
    ensure!(data["Job"]["request_id"] == ID, "unexpected reply: {data}");
    Ok(data["Job"].take())
}

fn payload_pid(reg: &Registry) -> Result<i32> {
    let attempts = reg.by_request(ID)?;
    ensure!(attempts.len() == 1, "expected exactly one compute attempt");
    let reservation = reg
        .reservation(&attempts[0].attempt_id)?
        .context("reservation")?;
    Ok(i32::try_from(
        reservation.process_group_id.context("payload PID")?,
    )?)
}

#[test]
#[ignore = "e2e: needs a built workspan binary, tmux and mkfifo"]
fn compute_peer_resumes_bytes_without_relaunch_and_fences_cancellation() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    let _lock = env_lock();
    let db = sb.path("state/worker.db");
    let _db = EnvGuard::set("BN_WORKER_DB", &db);
    let revision = sb.git(["rev-parse", "HEAD"])?;
    let fifo = sb.path("compute input");
    ensure!(sb
        .command(Path::new("mkfifo"))
        .arg(&fifo)
        .status()?
        .success());
    // Closing this handle also gives cat EOF if the test fails before cancellation.
    let mut input = OpenOptions::new().read(true).write(true).open(&fifo)?;
    let submit = json!({"Submit": {
        "request_id": ID,
        "checkout": sb.repo(),
        "revision": revision.expect_success()?.stdout.trim(),
        "memory_mb": 16,
        "command": ["/bin/cat", "-u", fifo]
    }});
    let started = peer(&sb, &submit)?;
    let generation = started["generation"]
        .as_str()
        .context("missing generation")?;
    let status = || peer(&sb, &json!({"Status": ID}));
    let read = |offset: u64| {
        peer(
            &sb,
            &json!({"Log": {
                "request_id": ID, "generation": generation, "offset": offset
            }}),
        )
    };
    let cancel = |token: &str| {
        peer(
            &sb,
            &json!({"Cancel": {
                "request_id": ID, "generation": token
            }}),
        )
    };
    let wait_bytes = |n: usize| {
        sb.wait_for("compute output", WAIT, |_| {
            status().is_ok_and(|r| r["state"] == "RUNNING" && r["log_size"] == n)
        })
    };

    let prefix = b"\0\xffstart";
    input.write_all(prefix)?;
    wait_bytes(prefix.len())?;
    let reg = Registry::open(&db)?;
    let pid = payload_pid(&reg)?;
    ensure!(bn_core::signal::process_exists(pid));
    let panes = || {
        sb.tmux(&[
            "-L",
            "orch",
            "list-panes",
            "-a",
            "-F",
            "#{session_name} #{pane_pid}",
        ])
    };
    let original = panes()?;
    ensure!(original.status.success() && original.stdout.starts_with(b"compute-build-42 "));
    let first = read(0)?;
    ensure!(first["log"]["bytes"] == json!(prefix));
    let cursor = first["log"]["next_offset"]
        .as_u64()
        .context("byte cursor")?;

    let duplicate = peer(&sb, &submit)?;
    ensure!(duplicate["generation"] == generation && duplicate["state"] == "RUNNING");
    ensure!(cancel("stale").is_err_and(|e| e.to_string().contains("generation mismatch")));
    let suffix = b"\n--- exited 0 ---\x80";
    input.write_all(suffix)?;
    wait_bytes(prefix.len() + suffix.len())?;
    ensure!(panes()?.stdout == original.stdout && payload_pid(&reg)? == pid);
    let resumed = read(cursor)?;
    ensure!(resumed["log"]["bytes"] == json!(suffix));
    ensure!(resumed["log"]["next_offset"] == prefix.len() + suffix.len());

    cancel(generation)?;
    sb.wait_for("cancelled payload and tmux owner exit", WAIT, |_| {
        !bn_core::signal::process_exists(pid)
            && status().is_ok_and(|r| r["state"] == "FAILED" && r["result"] == "cancelled")
            && panes().is_ok_and(|p| p.stdout.is_empty())
    })?;
    let terminal = peer(&sb, &submit)?;
    ensure!(terminal["generation"] == generation && terminal["exit_code"] == 137);
    ensure!(payload_pid(&reg)? == pid && panes()?.stdout.is_empty());
    sb.assert_host_untouched()
}
