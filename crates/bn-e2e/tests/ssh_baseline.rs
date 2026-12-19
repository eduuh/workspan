//! Count SSH invocations, not network handshakes: OpenSSH owns connection reuse.

use anyhow::{ensure, Context, Result};
use bn_e2e::{proof, shims::Behavior, Sandbox};
use std::net::TcpListener;
use std::time::Duration;

fn ssh_calls(sb: &Sandbox) -> Vec<String> {
    sb.shim_calls()
        .into_iter()
        .filter_map(|(name, _, args)| (name == "ssh").then_some(args))
        .collect()
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn connect_picker_and_attach_cost() -> Result<()> {
    let sb = Sandbox::new()?;
    std::fs::create_dir_all(sb.path("home/.ssh"))?;
    std::fs::write(
        sb.path("home/.ssh/config"),
        "Host fixture\n  HostName fixture.invalid\n",
    )?;
    sb.fake_agent("ssh", &Behavior::Succeed)?;

    let list = sb.workspan(["machine", "connect", "--pick-stage", "list"])?;
    list.expect_success()?;
    ensure!(list.stdout.contains("fixture") && ssh_calls(&sb).is_empty());
    sb.workspan(["machine", "connect", "--pick-stage", "preview", "fixture"])?
        .expect_success()?;
    let previews = ssh_calls(&sb).len();
    ensure!(previews <= 1, "unexpected picker fan-out: {previews}");
    eprintln!("SSH calls: list=0 preview={previews}");

    for stage in ["first attach", "repeat attach"] {
        let before = ssh_calls(&sb).len();
        sb.workspan(["machine", "connect", "fixture"])?
            .expect_success()?;
        let calls = ssh_calls(&sb);
        let added = &calls[before..];
        ensure!(
            added.len() == 1
                && added[0].contains("-t fixture")
                && added[0].contains("tmux new-session -A"),
            "{stage}: expected a single attach-or-create, got {added:?}"
        );
    }

    sb.fake_agent("ssh", &Behavior::Fail(255))?;
    let dropped = sb.workspan(["machine", "connect", "fixture"])?;
    ensure!(dropped.code != Some(0) && dropped.stderr.contains("fixture"));
    ensure!(
        ssh_calls(&sb).len() == previews + 3,
        "direct attach retried a failed login"
    );
    if proof::tmux_available() {
        let binary = sb.path("home/.config/bn/workspan");
        sb.tmux(&["new-session", "-d", "-s", "client", "sleep", "30"])?;
        // The legacy wrapper assigns `status`, which is read-only in zsh.
        sb.tmux(&["set-option", "-g", "default-shell", "/bin/sh"])?;
        let start = sb.tmux(&[
            "new-window",
            "-d",
            "-t",
            "client:",
            "-c",
            sb.repo().to_str().context("sandbox path")?,
            binary.to_str().context("binary path")?,
            "machine",
            "connect",
            "--window",
            "fixture",
        ])?;
        ensure!(
            start.status.success(),
            "failed to create isolated client: {start:?}"
        );
        sb.wait_for("managed SSH attempt", Duration::from_secs(5), |s| {
            ssh_calls(s).len() > previews + 3
        })?;
        let panes = sb.tmux(&["list-panes", "-a", "-F", "#{pane_id} #{session_name}"])?;
        let output = String::from_utf8(panes.stdout)?;
        let pane = output
            .lines()
            .find_map(|row| {
                row.split_once(' ')
                    .filter(|(_, session)| session.contains("fixture"))
                    .map(|(id, _)| id)
            })
            .context("no managed view")?;
        sb.wait_for("managed failure", Duration::from_secs(3), |s| {
            s.capture_pane(pane)
                .is_ok_and(|text| text.contains("exit this local shell"))
        })
        .with_context(|| format!("pane: {:?}", sb.capture_pane(pane)))?;
        eprintln!("SSH exit 255: direct attach exited; managed view offered a local shell");
    }
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn plan_forward_on_an_occupied_local_port() -> Result<()> {
    let sb = Sandbox::new()?;
    let busy = TcpListener::bind(("127.0.0.1", 0))?;
    let port = busy.local_addr()?.port().to_string();
    sb.fake_agent("ssh", &Behavior::Fail(255))?;
    let browsers = ["xdg-open", "open", "explorer.exe", "wslview"];
    for name in browsers {
        sb.fake_agent(name, &Behavior::Succeed)?;
    }
    let mut child = sb
        .command(&sb.path("home/.config/bn/workspan"))
        .args(["plan", "view", "--host", "fixture", "--port", &port])
        .spawn()?;
    let outcome = sb.wait_for("forward retry", Duration::from_secs(10), |s| {
        ssh_calls(s).len() >= 2
    });
    let _ = child.kill();
    child.wait()?;
    outcome?;
    let attempts = ssh_calls(&sb);
    let opened = sb
        .shim_calls()
        .iter()
        .filter(|(name, _, _)| browsers.contains(&name.as_str()))
        .count();
    eprintln!(
        "Occupied port: {} forward attempts, {opened} browser requests",
        attempts.len()
    );
    ensure!(attempts
        .iter()
        .all(|args| args.contains("ExitOnForwardFailure=yes")
            && args.contains(&format!("-L {port}:127.0.0.1:{port}"))));
    ensure!(
        opened <= 1,
        "a failed forward reopened the browser on retry"
    );
    Ok(())
}
