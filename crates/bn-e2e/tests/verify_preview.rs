#![allow(
    clippy::panic_in_result_fn,
    reason = "assertions report test failures; Result propagates sandbox setup errors"
)]

//! Verification preflight through the real CLI, including its no-write contract.
//! Run with: `cargo test -p bn-e2e --test verify_preview -- --ignored --test-threads=1`

use bn_e2e::Sandbox;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn configure_command(sb: &Sandbox, command: &str) -> anyhow::Result<()> {
    std::fs::write(
        sb.path("home/.bn/config/config.toml"),
        format!(
            "[repo.repo]\nverify = {}\n",
            serde_json::to_string(command)?
        ),
    )?;
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary and python3"]
fn interactive_stdin_and_foreground_are_preserved() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    configure_command(
        &sb,
        "IFS= read -r value && test \"$value\" = accepted && printf 'stdin accepted\\n' && sleep 0.05",
    )?;
    job(&sb, "blocked", "sleep 10")?;
    let script = r#"
import errno, os, pty, select, signal, subprocess, sys, termios, time, traceback

pid, master = pty.fork()
if pid == 0:
    try:
        previous = os.tcgetpgrp(0)
        attributes = termios.tcgetattr(0)
        attributes[3] |= termios.TOSTOP
        termios.tcsetattr(0, termios.TCSANOW, attributes)
        for args, code in (([], 0), (['--json'], 0), (['--json', '--job', 'blocked'], 124)):
            run = subprocess.run([sys.argv[1], 'verify', '--timeout', '1', *args],
                                 timeout=10)
            assert run.returncode == code, run.returncode
            assert os.tcgetpgrp(0) == previous, 'foreground terminal was not restored'
        print('pty-success', flush=True)
    except BaseException:
        traceback.print_exc()
        os._exit(1)
    os._exit(0)

data = bytearray()
try:
    os.write(master, b'accepted\naccepted\n')
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if not select.select([master], [], [], 0.05)[0]:
            continue
        try:
            chunk = os.read(master, 65536)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            break
        if not chunk:
            break
        data.extend(chunk)
    else:
        raise AssertionError('isolated PTY verification exceeded watchdog')
    status = os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
    assert status.si_code == os.CLD_EXITED and status.si_status == 0, data.decode(errors='replace')
    assert b'pty-success' in data, data
finally:
    try:
        foreground = os.tcgetpgrp(master)
    except OSError:
        foreground = 0
    for group in (foreground, pid):
        try:
            if group > 0 and os.getsid(group) == pid:
                os.killpg(group, signal.SIGKILL)
        except ProcessLookupError:
            pass
    os.close(master)
    try:
        os.waitpid(pid, 0)
    except ChildProcessError:
        pass
"#;
    let output = sb
        .command(Path::new("python3"))
        .args(["-c", script])
        .arg(sb.path("home/.config/bn/workspan"))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn concurrent_workspace_change_is_kept_as_noncurrent_evidence() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    let source = sb.repo().join("main.rs");
    std::fs::write(&source, "fn main() {}\n")?;
    sb.git(["add", "main.rs"])?.expect_success()?;
    sb.git(["commit", "-qm", "source"])?.expect_success()?;
    let head = sb.git(["rev-parse", "HEAD"])?.stdout;
    let ready = sb.path("state/verify-ready");
    let release = sb.path("state/verify-release");
    let command = format!(
        "touch '{}'; n=0; while [ ! -f '{}' ] && [ \"$n\" -lt 500 ]; do n=$((n+1)); sleep 0.01; done; test -f '{}'",
        ready.display(), release.display(), release.display()
    );
    std::fs::write(
        sb.path("home/.bn/config/config.toml"),
        format!(
            "[repo.repo]\nverify = {}\nproof_inputs = [\"main.rs\"]\n",
            serde_json::to_string(&command)?
        ),
    )?;
    let run = std::thread::scope(|scope| -> anyhow::Result<_> {
        let verifier = scope.spawn(|| sb.workspan(["verify", "--json"]));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reached = ready.exists();
        std::fs::write(&source, "fn main() { println!(\"changed\"); }\n")?;
        std::fs::write(&release, "")?;
        anyhow::ensure!(reached, "verification never reached the execution boundary");
        verifier.join().expect("verification thread")
    })?;
    run.expect_success()?;
    let value: Value = serde_json::from_str(&run.stdout)?;
    assert_eq!(value["data"]["pass"], true);
    let proof_id = value["data"]["proof"].as_str().expect("captured proof");
    let listing = sb.workspan(["proof", "list", "--json"])?;
    listing.expect_success()?;
    let listing: Value = serde_json::from_str(&listing.stdout)?;
    let proof = listing["data"]["proofs"]
        .as_array()
        .expect("proof list")
        .iter()
        .find(|p| p["id"] == proof_id)
        .expect("recorded proof");
    let verification = &proof["verification"];
    assert_eq!(verification["terminal"], "passed");
    assert_eq!(verification["workspace"]["before"]["state"], "complete");
    assert_eq!(verification["workspace"]["after"]["state"], "complete");
    assert_ne!(
        verification["workspace"]["before"],
        verification["workspace"]["after"]
    );
    let run_id = verification["identity"]["run_id"]
        .as_str()
        .expect("verification identity");
    assert_eq!(
        value["data"]["verification"]["identity"]["run_id"].as_str(),
        Some(run_id)
    );
    assert_eq!(verification["log_ref"], proof["attachment"]);
    assert_eq!(sb.git(["rev-parse", "HEAD"])?.stdout, head);
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn timed_out_zero_exit_keeps_partial_output_and_correlated_proof() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    configure_command(
        &sb,
        "trap 'exit 0' TERM; printf 'partial-out\\n'; printf 'partial-err\\n' >&2; sleep 10",
    )?;
    let run = sb.workspan(["verify", "--timeout", "2", "--json"])?;
    let result: Value = serde_json::from_str(&run.stdout)?;
    assert_eq!(run.code, Some(124));
    assert_eq!(result["data"]["pass"], false);
    assert_eq!(result["data"]["code"], 124);
    assert_eq!(result["data"]["verification"]["exit_code"], 0);
    assert_eq!(result["data"]["verification"]["terminal"], "timed_out");
    let proof_id = result["data"]["proof"].as_str().expect("timeout proof");
    let listing = sb.workspan(["proof", "list", "--json"])?;
    listing.expect_success()?;
    let listing: Value = serde_json::from_str(&listing.stdout)?;
    let proof = listing["data"]["proofs"]
        .as_array()
        .expect("proof list")
        .iter()
        .find(|p| p["id"] == proof_id)
        .expect("archived proof");
    assert_eq!(proof["exit"], 124);
    assert_eq!(proof["verification"]["terminal"], "timed_out");
    assert_eq!(
        proof["verification"]["identity"]["run_id"],
        result["data"]["verification"]["identity"]["run_id"]
    );
    assert!(proof["bytes"].as_u64().unwrap_or(0) > 0);
    let attachment = proof["attachment"].as_str().expect("retained log");
    assert_eq!(proof["verification"]["log_ref"], attachment);
    let evidence = files(&sb.path("notes"))?
        .into_iter()
        .find(|(path, _)| path.file_name().and_then(|name| name.to_str()) == Some(attachment))
        .expect("attachment exists")
        .1;
    let evidence = String::from_utf8(evidence)?;
    assert!(evidence.contains("partial-out"));
    assert!(evidence.contains("partial-err"));
    Ok(())
}

fn job(sb: &Sandbox, name: &str, script: &str) -> anyhow::Result<PathBuf> {
    let dir = sb.path("home/.bn/config/jobs");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.sh"));
    std::fs::write(&path, script)?;
    Ok(path)
}

fn files(root: &Path) -> anyhow::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut result = BTreeMap::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            result.insert(path.clone(), Vec::new());
            result.extend(files(&path)?);
        } else {
            result.insert(path.clone(), std::fs::read(path)?);
        }
    }
    Ok(result)
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn configured_command_preview_does_not_execute_or_write_verification_state() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    let command = "printf 'must not run' > executed; exit 7";
    configure_command(&sb, command)?;
    // Any first command writes the daily catch-up marker; let it land before the snapshot.
    sb.workspan(["version", "--json"])?.expect_success()?;
    let notes = files(&sb.path("notes"))?;
    let state = files(&sb.path("state"))?;

    let run = sb.workspan(["verify", "--dry-run", "--json"])?;
    run.expect_success()?;
    let value: Value = serde_json::from_str(&run.stdout)?;
    let cwd = value["data"]["cwd"].as_str().expect("preview cwd");

    assert_eq!(value["ok"], true);
    assert_eq!(value["command"], "verify");
    assert_eq!(value["data"]["dry_run"], true);
    assert_eq!(value["data"]["job"], command);
    assert_eq!(
        std::fs::canonicalize(cwd)?,
        std::fs::canonicalize(sb.repo())?
    );
    assert_eq!(
        value["data"]["steps"],
        json!([{"kind": "command", "label": command, "command": command}])
    );
    assert!(!sb.repo().join("executed").exists());
    assert_eq!(files(&sb.path("notes"))?, notes);
    assert_eq!(files(&sb.path("state"))?, state);
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn conventional_jobs_are_previewed_in_execution_order() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    let lint = job(&sb, "lint", "touch lint-ran")?;
    let build = job(&sb, "build", "touch build-ran")?;
    let test = job(&sb, "test", "touch test-ran")?;

    let run = sb.workspan(["verify", "--dry-run", "--json"])?;
    run.expect_success()?;
    let value: Value = serde_json::from_str(&run.stdout)?;

    assert_eq!(value["data"]["job"], "build+test+lint");
    assert_eq!(
        value["data"]["steps"],
        json!([
            {"kind": "script", "label": "build", "path": build},
            {"kind": "script", "label": "test", "path": test},
            {"kind": "script", "label": "lint", "path": lint}
        ])
    );
    assert!(!sb.repo().join("build-ran").exists());
    assert!(!sb.repo().join("test-ran").exists());
    assert!(!sb.repo().join("lint-ran").exists());
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn configured_command_takes_precedence_over_conventional_jobs() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    configure_command(&sb, "native-check --all")?;
    job(&sb, "build", "exit 1")?;
    job(&sb, "test", "exit 1")?;

    let run = sb.workspan(["verify", "--dry-run", "--json"])?;
    run.expect_success()?;
    let value: Value = serde_json::from_str(&run.stdout)?;

    assert_eq!(
        value["data"]["steps"],
        json!([{"kind": "command", "label": "native-check --all", "command": "native-check --all"}])
    );
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn explicit_job_takes_precedence_over_configured_command() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    configure_command(&sb, "touch native-ran")?;
    let path = job(&sb, "lint", "touch lint-ran")?;

    let run = sb.workspan(["verify", "--dry-run", "--job", "lint", "--json"])?;
    run.expect_success()?;
    let value: Value = serde_json::from_str(&run.stdout)?;

    assert_eq!(value["data"]["job"], "lint");
    assert_eq!(
        value["data"]["steps"],
        json!([{"kind": "script", "label": "lint", "path": path}])
    );
    assert!(!sb.repo().join("native-ran").exists());
    assert!(!sb.repo().join("lint-ran").exists());
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn plain_preview_names_the_directory_and_script_without_claiming_a_pass() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    let path = job(&sb, "test", "touch test-ran")?;

    let run = sb.workspan(["verify", "--dry-run"])?;
    run.expect_success()?;

    assert!(run.stdout.contains("DRY RUN"));
    assert!(run.stdout.contains(sb.repo().to_str().unwrap()));
    assert!(run.stdout.contains(path.to_str().unwrap()));
    assert!(!run.stdout.contains("PASS"));
    assert!(!sb.repo().join("test-ran").exists());
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn missing_explicit_job_fails_instead_of_previewing_the_configured_command() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    configure_command(&sb, "touch native-ran")?;

    let run = sb.workspan(["verify", "--dry-run", "--job", "missing"])?;

    assert_eq!(run.code, Some(1));
    assert!(run.output().contains("no 'missing' job"));
    assert!(!sb.repo().join("native-ran").exists());
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn an_unconfigured_gate_is_not_a_successful_preview() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;

    let run = sb.workspan(["verify", "--dry-run"])?;

    assert_eq!(run.code, Some(1));
    assert!(run.output().contains("no build, test, or lint job"));
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn preview_cannot_be_used_to_capture_proof_or_preview_the_pre_land_gate() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;

    let proof = sb.workspan(["verify", "--dry-run", "--for", "w1"])?;
    let gate = sb.workspan(["gate", "--dry-run"])?;

    assert_eq!(proof.code, Some(2));
    assert!(proof.output().contains("cannot be used with"));
    assert_eq!(gate.code, Some(2));
    assert!(gate.output().contains("unexpected argument '--dry-run'"));
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn ordinary_verification_still_runs_and_returns_its_existing_result_shape() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    configure_command(&sb, "touch executed; exit 7")?;

    let run = sb.workspan(["verify", "--json"])?;
    let value: Value = serde_json::from_str(&run.stdout)?;

    assert_eq!(run.code, Some(7));
    assert_eq!(value["data"]["pass"], false);
    assert_eq!(value["data"]["code"], 7);
    assert!(value["data"].get("proof").is_some());
    assert!(value["data"].get("dry_run").is_none());
    assert!(sb.repo().join("executed").exists());
    Ok(())
}
