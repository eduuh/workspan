use super::{peer, Started, Target};
use crate::cmd::agent::{emit_agent_launch, Harness, LaunchPlan};
use bn_core::tmux::{tmux_command, tmux_ok, tmux_try, TmuxError};
use serde::{Deserialize, Serialize};
use std::io::{self, Error};
use std::process::{Command, Stdio};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cmd::agent) struct Launch {
    harness: String,
    seed: Option<String>,
    yolo: bool,
    fresh: bool,
    session: String,
    resume_session: Option<String>,
    resume_prompt: Option<String>,
    add_dirs: Vec<String>,
    one_shot: bool,
    passthrough: Vec<String>,
}

pub(in crate::cmd::agent) fn launch_args(
    harness: Harness,
    plan: &LaunchPlan,
    session_id: &str,
) -> Launch {
    Launch {
        harness: harness.bin().into(),
        seed: plan.seed.clone(),
        yolo: plan.yolo_force,
        fresh: plan.fresh,
        session: plan.session.as_deref().unwrap_or(session_id).into(),
        resume_session: plan.resume_session.clone(),
        resume_prompt: plan.resume_prompt.clone(),
        add_dirs: plan.add_dirs.clone(),
        one_shot: plan.one_shot,
        passthrough: plan.passthrough.clone(),
    }
}

enum Place {
    NewSession,
    NewWindow,
    IdleShell(String),
    Running,
}

fn place(session: &str, window: &str) -> io::Result<Place> {
    let rows = match tmux_try(&[
        "list-windows",
        "-t",
        &format!("={session}"),
        "-F",
        "#{window_id}\t#{window_name}",
    ]) {
        Ok(rows) => rows,
        Err(TmuxError::NoServer | TmuxError::NoTarget(_)) => return Ok(Place::NewSession),
        Err(e) => return Err(Error::other(e)),
    };
    let Some((id, _)) = rows
        .lines()
        .filter_map(|row| row.split_once('\t'))
        .find(|(_, name)| *name == window)
    else {
        return Ok(Place::NewWindow);
    };
    let panes = tmux_try(&[
        "list-panes",
        "-t",
        id,
        "-F",
        "#{pane_id}\t#{pane_pid}\t#{pane_active}\t#{pane_start_command}",
    ])
    .map_err(Error::other)?;
    let mut active = None;
    for row in panes.lines() {
        let mut fields = row.splitn(4, '\t');
        let (Some(pane), Some(pid), Some(selected), Some(start)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(Error::other("invalid peer tmux pane"));
        };
        if !start.is_empty()
            || Command::new("pgrep")
                .args(["-P", pid])
                .stdout(Stdio::null())
                .status()?
                .code()
                != Some(1)
        {
            return Ok(Place::Running);
        }
        if selected == "1" {
            active = Some(pane.to_owned());
        }
    }
    active
        .map(Place::IdleShell)
        .ok_or_else(|| Error::other("no active peer pane"))
}

pub(super) fn start(target: &Target, launch: &Launch) -> io::Result<Started> {
    if Harness::parse(Some(&launch.harness)).is_none() {
        return Err(Error::other("unknown remote harness"));
    }
    let session = target.repo.replace('.', "_");
    let window = target.window();
    let place = place(&session, &window)?;
    let mut cmd = match &place {
        Place::NewSession => tmux_command(&["new-session", "-d", "-s", &session, "-n", &window]),
        Place::NewWindow => tmux_command(&[
            "new-window",
            "-d",
            "-t",
            &format!("={session}:"),
            "-n",
            &window,
        ]),
        // Never type into or kill an idle shell. Zoom its new sibling until the agent exits.
        Place::IdleShell(pane) => {
            tmux_command(&["split-window", "-P", "-F", "#{pane_id}", "-t", pane])
        }
        Place::Running => return Ok(Started::Running),
    };
    if let Some(reason) = bn_core::agent_pause::refusal() {
        return Err(Error::other(reason));
    }
    let wt = peer::checkout(&target.root, &target.repo, &target.branch)?;
    // The existing tmux server may have inherited a different runtime directory than ssh.
    cmd.args([
        "-e",
        &format!(
            "XDG_RUNTIME_DIR={}",
            std::env::var("XDG_RUNTIME_DIR").unwrap_or_default()
        ),
        "-e",
        &format!("TMPDIR={}", std::env::temp_dir().display()),
    ]);
    cmd.arg("-c")
        .arg(wt)
        .arg("--")
        .arg(std::env::current_exe()?)
        .args(["agent", "remote-run"]);
    if !matches!(place, Place::IdleShell(_)) {
        cmd.arg("--hold");
    }
    // Prompts must not become tmux commands, pane history, or SSH arguments. The runner
    // consumes the private file exactly once, including if tmux later respawns the pane.
    let mut spec = tempfile::Builder::new()
        .prefix("launch-")
        .rand_bytes(24)
        .tempfile_in(bn_core::editor::ensure_runtime_dir())?;
    serde_json::to_writer(&mut spec, launch)?;
    let id = spec
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::other("invalid launch id"))?;
    let out = cmd.arg(id).output()?;
    if !out.status.success() {
        return Err(Error::other(format!(
            "tmux launch failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    spec.disable_cleanup(true);
    if matches!(place, Place::IdleShell(_)) {
        let pane = String::from_utf8_lossy(&out.stdout);
        let _ = tmux_ok(&["resize-pane", "-Z", "-t", pane.trim()]);
    }
    Ok(Started::Started)
}

fn take_launch(id: &str) -> io::Result<Launch> {
    if !id
        .strip_prefix("launch-")
        .is_some_and(|s| s.len() == 24 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(Error::other("invalid launch id"));
    }
    let path = bn_core::editor::runtime_dir().join(id);
    let file = std::fs::File::open(&path)?;
    std::fs::remove_file(path)?;
    Ok(serde_json::from_reader(file)?)
}

pub(crate) fn run(cfg: &crate::Config, id: &str, hold: bool) -> ! {
    if hold {
        let status = std::env::current_exe()
            .and_then(|exe| Command::new(exe).args(["agent", "remote-run", id]).status());
        if status.is_ok_and(|s| s.success()) {
            std::process::exit(0);
        }
        eprintln!("workspan agent launch failed; keeping this window for ten minutes");
        std::thread::sleep(std::time::Duration::from_secs(600));
        std::process::exit(1);
    }
    let launch =
        take_launch(id).unwrap_or_else(|e| crate::fail(&format!("workspan agent launch: {e}")));
    crate::harness_dispatch::refuse_if_agents_paused(false, "agent launch --host");
    emit_agent_launch(
        cfg,
        Some(launch.harness),
        None,
        launch.seed,
        None,
        launch.yolo,
        launch.fresh,
        Some(launch.session),
        launch.resume_session,
        launch.resume_prompt,
        launch.add_dirs,
        launch.one_shot,
        launch.passthrough,
    )
}
