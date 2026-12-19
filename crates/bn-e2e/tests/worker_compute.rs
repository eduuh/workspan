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

#[test]
#[ignore = "subprocess payload for the remote app fixture"]
fn app_listener_fixture() {
    let Some(port) = std::env::var_os("WORKSPAN_E2E_APP_LISTENER") else {
        return;
    };
    let _listener =
        std::net::TcpListener::bind(("127.0.0.1", port.to_str().unwrap().parse::<u16>().unwrap()))
            .unwrap();
    std::thread::sleep(Duration::from_secs(35));
}

#[test]
#[ignore = "e2e: needs a built workspan binary and isolated tmux"]
fn app_start_is_idempotent_and_stop_only_returns_its_own_slot() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = Sandbox::new()?;
    let _lock = env_lock();
    let _db = EnvGuard::set("BN_WORKER_DB", sb.path("state/app.db"));
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let _port = EnvGuard::set("WORKSPAN_E2E_APP_LISTENER", port.to_string());
    let jobs = sb.path("notes/jobs/demo");
    std::fs::create_dir_all(&jobs)?;
    let argv =
        json!({"argv": [std::env::current_exe()?, "--ignored", "--exact", "app_listener_fixture"]});
    std::fs::write(jobs.join("start.json"), serde_json::to_vec(&argv)?)?;
    sb.seed_bare_repo("demo")?;
    let call = |op: Value| -> Result<Value> {
        let run = sb.bn_stdin(["worker", "compute-v1"], &json!({"App":op}).to_string())?;
        let response: std::result::Result<Value, String> =
            serde_json::from_str(&run.expect_success()?.stdout).with_context(|| run.output())?;
        Ok(response.map_err(anyhow::Error::msg)?["App"].clone())
    };
    let start = || call(json!({"Start":{"repo":"demo","ports":[port],"request_id":"app-demo"}}));
    let status = || call(json!({"Status":{"repo":"demo"}}));
    let stop = |generation: &str| call(json!({"Stop":{"repo":"demo","generation":generation}}));
    ensure!(start().is_err_and(|e| e.to_string().contains("unavailable")));
    ensure!(status()?.is_null());
    drop(listener);
    let first = start()?;
    let generation = first["generation"].as_str().context("missing generation")?;
    let duplicate = start()?;
    ensure!(
        duplicate["request_id"] == first["request_id"] && duplicate["generation"] == generation
    );
    ensure!(stop("stale").is_err_and(|e| e.to_string().contains("generation changed")));
    let ready = sb.wait_for("owned loopback listener", WAIT, |_| {
        status().is_ok_and(|s| s["ready"] == json!([port]))
    });
    let last = status()?;
    let stopped = stop(generation)?;
    ready.with_context(|| format!("last app status: {last}"))?;
    ensure!(stopped.is_null() && status()?.is_null());
    ensure!(start().is_err_and(|e| e.to_string().contains("previously submitted")));
    ensure!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
    let leases = sb.path("projects/worktree/demo/_pool/leases.json");
    ensure!(!std::fs::read_to_string(leases)?.contains("remote-app"));
    sb.assert_host_untouched()
}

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
