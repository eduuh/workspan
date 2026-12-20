//! Count SSH invocations, not network handshakes: OpenSSH owns connection reuse.

use anyhow::{ensure, Context, Result};
use bn_core::worker::transport::shq;
use bn_e2e::{proof, shims::Behavior, Sandbox};
use std::net::TcpListener;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

fn ssh_calls(sb: &Sandbox) -> Vec<String> {
    sb.shim_calls()
        .into_iter()
        .filter_map(|(name, _, args)| (name == "ssh").then_some(args))
        .collect()
}

fn sandbox() -> Result<Sandbox> {
    let sb = Sandbox::new()?;
    std::fs::create_dir_all(sb.path("home/.ssh"))?;
    std::fs::write(
        sb.path("home/.ssh/config"),
        "Host fixture\n  HostName fixture.invalid\n",
    )?;
    Ok(sb)
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn status_reads_the_agent_directory_without_starting_a_remote_probe() -> Result<()> {
    let sb = sandbox()?;
    sb.fake_agent("ssh", &Behavior::Fail(255))?;
    std::fs::write(
        sb.path("home/.ssh/config"),
        "# >>> bn mesh fixture >>>\nHost fixture\n  HostName fixture.invalid\n# <<< bn mesh fixture <<<\n",
    )?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let directory = serde_json::json!({
        "fetched_at": now.as_secs(),
        "entries": [{"host":"fixture", "reachable":true, "worker":null,
            "agents":[{"target":"api:work", "has_window":true, "state":"waiting"}]}]
    });
    std::fs::write(
        sb.path("state/mesh-directory.json"),
        serde_json::to_vec(&directory)?,
    )?;
    let row = sb.workspan(["tmux-row"])?;
    ensure!(
        row.expect_success()?.stdout.contains("api:work"),
        "{}",
        row.output()
    );
    ensure!(ssh_calls(&sb).is_empty());
    sb.workspan(["tmux-row", "--refresh-mesh"])?
        .expect_success()?;
    let calls = ssh_calls(&sb);
    ensure!(
        calls.len() == 1 && calls[0].contains("BN_MESH_SNAPSHOT_V1=1"),
        "{calls:?}"
    );
    ensure!(!sb.workspan(["tmux-row"])?.stdout.contains("api:work"));
    ensure!(ssh_calls(&sb).len() == 1);
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn connect_picker_and_attach_cost() -> Result<()> {
    let sb = sandbox()?;
    sb.fake_agent("ssh", &Behavior::Succeed)?;
    let list = sb.workspan(["machine", "connect", "--pick-stage", "list"])?;
    list.expect_success()?;
    ensure!(list.stdout.contains("fixture") && ssh_calls(&sb).is_empty());
    sb.workspan(["machine", "connect", "--pick-stage", "preview", "fixture"])?
        .expect_success()?;
    ensure!(ssh_calls(&sb).is_empty(), "passive preview started SSH");
    sb.workspan(["machine", "connect", "--pick-stage", "refresh", "fixture"])?
        .expect_success()?;
    ensure!(
        ssh_calls(&sb).len() == 1,
        "refresh did not probe just one host"
    );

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
        ssh_calls(&sb).len() == 4,
        "direct attach retried a failed login"
    );
    Ok(())
}

fn open_view(sb: &Sandbox, options: &[&str]) -> Result<()> {
    let binary = sb.path("home/.config/bn/workspan");
    let repo = sb.repo();
    let mut args = vec![
        "new-window",
        "-dP",
        "-F",
        "#{pane_id}",
        "-t",
        "client:",
        "-c",
        repo.to_str().context("sandbox path")?,
        binary.to_str().context("binary path")?,
        "machine",
        "connect",
        "--window",
        "fixture",
    ];
    args.extend_from_slice(options);
    let start = sb.tmux(&args)?;
    ensure!(start.status.success(), "cannot start view: {start:?}");
    let id = String::from_utf8(start.stdout)?;
    sb.wait_for("picker exit", Duration::from_secs(5), |s| {
        s.tmux(&[
            "list-panes",
            "-t",
            "client:",
            "-s",
            "-F",
            "#{pane_id}:#{pane_dead}",
        ])
        .is_ok_and(|o| {
            o.status.success()
                && !String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|p| p == format!("{}:0", id.trim()))
        })
    })?;
    let failure = sb.capture_pane(id.trim())?;
    ensure!(failure.is_empty(), "picker failed: {failure}");
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary and tmux"]
fn managed_view_reconnects_without_recreating_or_upgrading_access() -> Result<()> {
    // Run the test binary itself as the shim payload, inside the managed pane.
    if let Some(log) = std::env::var_os("BN_E2E_DROP_SSH") {
        if bn_e2e::shims::calls(Path::new(&log))
            .iter()
            .filter(|(name, _, _)| name == "ssh")
            .count()
            == 1
        {
            println!("\x1b[?1049hremote tmux");
            eprintln!("client_loop: send disconnect: Broken pipe");
            std::process::exit(255);
        }
        return Ok(());
    }
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = sandbox()?;
    sb.tmux(&["new-session", "-d", "-s", "client", "sleep", "30"])?;
    sb.tmux(&["set-option", "-g", "detach-on-destroy", "off"])?;
    sb.tmux(&["set-window-option", "-g", "remain-on-exit", "failed"])?;
    let mut client = sb
        .command(Path::new("tmux"))
        .args(["-C", "attach-session", "-t", "client"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    sb.wait_for("control client", Duration::from_secs(5), |s| {
        s.tmux(&["list-clients"])
            .is_ok_and(|o| !o.stdout.is_empty())
    })?;
    let exe = shq(&std::env::current_exe()?.to_string_lossy());
    sb.fake_agent("ssh", &Behavior::Script(format!(
        "exec env BN_E2E_DROP_SSH=\"$CALLS\" {exe} --ignored --exact managed_view_reconnects_without_recreating_or_upgrading_access --nocapture"
    )))?;
    open_view(&sb, &[])?;
    sb.wait_for("retry and normal detach", Duration::from_secs(8), |s| {
        ssh_calls(s).len() >= 2
            && s.tmux_sessions()
                .is_ok_and(|sessions| sessions == ["client"])
    })
    .with_context(|| {
        format!(
            "sessions: {:?}, calls: {:?}",
            sb.tmux_sessions(),
            ssh_calls(&sb)
        )
    })?;
    let calls = ssh_calls(&sb);
    ensure!(
        calls.len() == 2
            && calls[0].contains("new-session -A")
            && !calls[0].contains("BatchMode=yes")
    );
    ensure!(
        calls[1].contains("BatchMode=yes")
            && calls[1].contains("attach-session -t '=bn:'")
            && !calls[1].contains("new-session")
    );

    // A leftover user shell with the same display label is not a managed view.
    sb.tmux(&[
        "new-session",
        "-d",
        "-s",
        "host:fixture:bn:rw",
        "sleep",
        "30",
    ])?;
    sb.fake_agent("ssh", &Behavior::Hang)?;
    open_view(&sb, &[])?;
    sb.wait_for("live managed view", Duration::from_secs(5), |s| {
        ssh_calls(s).len() >= 3
    })
    .with_context(|| {
        format!(
            "windows: {:?} calls: {:?}",
            sb.tmux_windows(),
            ssh_calls(&sb)
        )
    })?;
    open_view(&sb, &[])?;
    open_view(&sb, &["--read-only"])?;
    open_view(&sb, &["--session", "other.dev"])?;
    sb.wait_for("distinct view keys", Duration::from_secs(5), |s| {
        ssh_calls(s).len() >= 5
    })?;
    let calls = ssh_calls(&sb);
    ensure!(
        calls.len() == 5 && sb.tmux_sessions()?.len() == 5,
        "{calls:?}"
    );
    ensure!(calls
        .iter()
        .any(|a| a.contains("attach-session -r -t '=bn:'") && !a.contains("SHELL")));
    ensure!(calls
        .iter()
        .any(|a| a.contains("attach-session -t '=other.dev:'")));
    client.wait()?;
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn remote_plan_uses_existing_notes_and_never_follows_a_link_out() -> Result<()> {
    let sb = sandbox()?;
    let plans = sb.path("notes/e2ehost/repo/feature/example/plans");
    std::fs::create_dir_all(&plans)?;
    std::fs::write(plans.join("page.html"), "the plan")?;
    let read = |branch: &str| sb.workspan(["plan", "html-v1", "--", "repo", branch]);
    let reply = read("feature/example")?;
    ensure!(
        reply.expect_success()?.stdout == "WORKSPAN-PLAN/1\nthe plan",
        "{}",
        reply.output()
    );
    ensure!(read("../repo/feature/example")?.code == Some(5));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&plans, sb.path("notes/e2ehost/repo/other"))?;
        ensure!(read("other")?.code == Some(5));
    }
    ensure!(std::fs::read_dir(sb.path("worktrees"))?.next().is_none());
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn plan_view_never_opens_an_unrelated_local_listener() -> Result<()> {
    if !proof::tmux_available() {
        return Ok(());
    }
    let sb = sandbox()?;
    let busy = TcpListener::bind(("127.0.0.1", 0))?;
    let port = busy.local_addr()?.port().to_string();
    sb.fake_agent("ssh", &Behavior::Fail(255))?;
    let browsers = ["xdg-open", "open", "explorer.exe", "wslview"];
    for name in browsers {
        sb.fake_agent(name, &Behavior::Succeed)?;
    }
    let outcome = sb.workspan(["plan", "view", "--host", "fixture", "--port", &port])?;
    ensure!(
        outcome.code == Some(1) && outcome.stderr.contains("already in use"),
        "{}",
        outcome.output()
    );
    ensure!(ssh_calls(&sb).is_empty());
    ensure!(!sb
        .shim_calls()
        .iter()
        .any(|(name, _, _)| browsers.contains(&name.as_str())));
    Ok(())
}
