#![cfg(unix)]

use anyhow::{ensure, Context, Result};
use bn_core::worker::transport::shq;
use bn_e2e::{proof, shims::Behavior, Sandbox};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

fn fixture() -> Result<Sandbox> {
    let sb = Sandbox::new()?;
    fs::create_dir_all(sb.path("home/.ssh"))?;
    fs::write(
        sb.path("home/.ssh/config"),
        "Host peer\n  HostName peer.invalid\n",
    )?;
    fs::create_dir_all(sb.path("peer/workspaces"))?;
    fs::write(
        sb.path("peer/workspaces/task.json"),
        serde_json::to_vec(&json!({
            "name": "task",
            "entries": [{"host":"peer", "repo":"repo", "branch":"main", "worktree":sb.repo(), "pooled":false}]
        }))?,
    )?;
    // The client has no manifest. Only the SSH shim runs the peer with its own state.
    sb.fake_agent(
        "ssh",
        &Behavior::Script(format!(
            "exec env -u TMUX -u TMUX_PANE BN_HOSTNAME=peer BN_STATE_DIR={} {} machine handoff-v1",
            shq(&sb.path("peer").to_string_lossy()),
            shq(&sb.path("home/.config/bn/workspan").to_string_lossy()),
        )),
    )?;
    Ok(sb)
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn workspace_files_round_trip_only_when_selected_and_verified() -> Result<()> {
    let sb = fixture()?;
    let send = |paths: &[&str]| {
        let mut args = vec![
            "--json",
            "machine",
            "send",
            "--host",
            "peer",
            "--workspace",
            "task",
        ];
        args.extend_from_slice(paths);
        sb.workspan(args)
    };
    let data = [0, 255, 10, 27].repeat(32768);
    fs::write(sb.repo().join("input"), &data)?;
    let uploaded = send(&["input", "remote file"])?;
    let result: Value = serde_json::from_str(&uploaded.expect_success()?.stdout)?;
    ensure!(result["data"]["bytes"] == data.len());
    ensure!(fs::read(sb.repo().join("remote file"))? == data);
    fs::write(sb.repo().join("input"), "do not overwrite")?;
    let refused = send(&["input", "remote file"])?;
    ensure!(refused.code != Some(0) && refused.output().contains("--overwrite"));
    send(&["--retrieve", "remote file", "result"])?.expect_success()?;
    ensure!(fs::read(sb.repo().join("result"))? == data);
    send(&["--overwrite", "input", "remote file"])?.expect_success()?;
    ensure!(fs::read(sb.repo().join("remote file"))? == b"do not overwrite");

    std::os::unix::fs::symlink(sb.root(), sb.repo().join("outside"))?;
    for path in ["../escaped", "outside/escaped"] {
        ensure!(send(&["--overwrite", "input", path])?.code != Some(0));
    }
    ensure!(!sb.path("escaped").exists());
    ensure!(send(&["--retrieve", "outside/gitconfig", "leak"])?.code != Some(0));
    ensure!(!sb.repo().join("leak").exists());

    // Simulate a sender whose source changed after it computed the digest.
    fs::create_dir_all(sb.path("state/workspaces"))?;
    let entry = json!({"repo":"repo", "branch":"main", "worktree":sb.repo(), "pooled":false});
    fs::write(
        sb.path("state/workspaces/task.json"),
        serde_json::to_vec(&json!({"name":"task", "entries":[entry]}))?,
    )?;
    let header = json!({"File":{
        "target":{"workspace":"task", "repo":"repo", "branch":"main", "worktree":sb.repo()},
        "path":"remote file",
        "operation":{"Write":{"stamp":{"bytes":4, "sha256":result["data"]["sha256"]}, "overwrite":true}}
    }});
    let failed = sb.bn_stdin(["machine", "handoff-v1"], &format!("{header}\noops"))?;
    ensure!(failed.stdout.contains("corrupt"), "{}", failed.output());
    ensure!(fs::read(sb.repo().join("remote file"))? == b"do not overwrite");
    ensure!(!fs::read_dir(sb.repo())?
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".part")));
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary and tmux"]
fn resume_restored_workspace_window_without_recreating_or_upgrading_it() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = fixture()?;
    let list = || {
        sb.workspan([
            "--json",
            "machine",
            "resume",
            "--workspace",
            "task",
            "--host",
            "peer",
            "--dry-run",
        ])
    };
    ensure!(list()?.expect_success()?.stdout.contains("missing"));
    ensure!(sb.tmux_sessions()?.is_empty());
    // A restored window has lost its @bn_* options, but name and cwd still agree.
    let repo = sb.repo();
    ensure!(sb
        .tmux(&[
            "new-session",
            "-d",
            "-s",
            "repo",
            "-n",
            "main",
            "-c",
            repo.to_str().context("cwd")?,
            "sleep",
            "60"
        ])?
        .status
        .success());
    let ready = list()?;
    ensure!(
        ready.expect_success()?.stdout.contains("repo:main"),
        "{}",
        ready.output()
    );
    ensure!(sb.tmux_sessions()? == ["repo"]);
    let mut client = sb
        .command(Path::new("tmux"))
        .args(["-C", "attach-session", "-t", "=repo:=main"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    sb.wait_for("control client", Duration::from_secs(5), |s| {
        s.tmux(&["list-clients"])
            .is_ok_and(|o| !o.stdout.is_empty())
    })?;
    let binary = sb.path("home/.config/bn/workspan");
    let open = |more: &[&str]| -> Result<()> {
        let mut argv = vec![
            "new-window",
            "-d",
            "-t",
            "repo:",
            binary.to_str().context("workspan path")?,
            "machine",
            "resume",
            "--select",
            "1",
        ];
        argv.extend_from_slice(more);
        ensure!(sb.tmux(&argv)?.status.success());
        sb.wait_for("managed view", Duration::from_secs(5), |s| {
            s.tmux_windows().is_ok_and(|w| w.len() == 2)
                && s.shim_calls()
                    .iter()
                    .any(|(_, _, args)| args.contains("attach-session"))
        })?;
        Ok(())
    };
    open(&["--workspace", "task", "--host", "peer", "--read-only"])?;
    let saved = sb.workspan(["--json", "machine", "resume", "--dry-run"])?;
    ensure!(
        saved.expect_success()?.stdout.contains("open"),
        "{}",
        saved.output()
    );
    open(&[])?;
    let calls = sb.shim_calls();
    let attaches: Vec<_> = calls
        .iter()
        .filter(|(_, _, args)| args.contains("attach-session"))
        .collect();
    ensure!(
        attaches.len() == 1
            && attaches[0].2.contains("'-r'")
            && attaches[0].2.contains("=repo:=main"),
        "{calls:?}"
    );
    ensure!(!calls
        .iter()
        .any(|(_, _, args)| args.contains("new-session")));
    drop(client.stdin.take());
    client.wait()?;
    Ok(())
}
