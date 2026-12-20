use super::*;
use anyhow::bail;
use std::fs;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempPath;

fn startup_enabled() -> Result<bool> {
    let delay = pane::option("@continuum-restore-max-delay")?
        .parse()
        .unwrap_or(10);
    Ok(pane::option("@continuum-restore")? == "on"
        && !pane::home()?.join("tmux_no_auto_restore").exists()
        && now()?.saturating_sub(server_started()?) <= delay
        && pane::option("@resurrect-restore-script-path")?.is_empty()
        && pane::option("@workspan_restored")?.is_empty())
}

/// Return true only to the caller responsible for post-restore recovery.
pub fn restore(startup: bool) -> Result<bool> {
    let store = locked_store()?;
    if startup && !startup_enabled()? {
        if pane::option(RECOVERY)? == "pending" {
            recovery_state("ready")?;
        }
        return Ok(false);
    }
    recovery_state("restoring")?;
    let result = restore_locked(&store, startup);
    if result.is_err() {
        let _ = recovery_state("failed");
        let _ = tmux_try(&["display-message", "Layout restore failed; auto-save paused. Retry workspan tmux restore or save explicitly."]);
    } else {
        recovery_state("ready")?;
    }
    result
}

fn restore_locked(store: &Store, startup: bool) -> Result<bool> {
    let Some(layout) = store.read(startup)? else {
        return Ok(false);
    };
    let sessions = tmux_try(&["list-sessions", "-F", "#{session_id} #{session_name}"])?;
    let existing = sessions
        .lines()
        .filter_map(|row| row.split_once(' '))
        .map(|(id, name)| (name, id))
        .collect::<HashMap<_, _>>();
    let mut created = HashMap::new();
    let mut replays = Vec::new();
    for (name, session) in &layout.sessions {
        if session.group.is_some() {
            continue;
        }
        let live = existing.get(name.as_str()).copied();
        if let Some(id) = restore_session(name, session, live, &mut replays)
            .with_context(|| format!("restore session {name}"))?
        {
            created.insert(name, id);
        }
    }
    for (name, session) in &layout.sessions {
        let Some(owner) = session.group.as_ref().and_then(|g| created.get(g)) else {
            continue;
        };
        if existing.contains_key(name.as_str()) {
            continue;
        }
        let id = tmux_try(&[
            "new-session",
            "-dP",
            "-F",
            "#{session_id}",
            "-s",
            &literal(name),
            "-t",
            owner,
        ])?;
        select_windows(id.trim(), session)?;
        created.insert(name, id.trim().to_string());
    }
    // Never start adopting panes while their replay processes are still writing.
    let deadline = Instant::now() + Duration::from_secs(10);
    while replays.iter().any(|p| p.exists()) {
        ensure!(
            Instant::now() < deadline,
            "timed out replaying pane history"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    if startup {
        tmux_try(&["set-option", "-g", "@workspan_restored", "1"])?;
        if tmux_try(&["list-clients", "-F", "#{client_name}"])?
            .lines()
            .count()
            == 1
        {
            for name in [&layout.previous, &layout.current] {
                if let Some(id) = created.get(name) {
                    tmux_try(&["switch-client", "-t", id])?;
                }
            }
        }
    }
    Ok(startup || !created.is_empty())
}

fn literal(text: &str) -> String {
    let mut value = text.replace('#', "##");
    if value.ends_with(';') {
        value.insert(value.len() - 1, '\\');
    }
    value
}

fn select_windows(id: &str, session: &Session) -> Result<()> {
    for index in [session.alternate, session.active].into_iter().flatten() {
        tmux_try(&["select-window", "-t", &format!("{id}:{index}")])?;
    }
    Ok(())
}

fn restore_session(
    name: &str,
    session: &Session,
    live: Option<&str>,
    replays: &mut Vec<TempPath>,
) -> Result<Option<String>> {
    let name = literal(name);
    let mut id = live.unwrap_or_default().to_owned();
    let mut restored = false;
    let occupied = if let Some(sid) = live {
        tmux_try(&[
            "list-windows",
            "-t",
            sid,
            "-F",
            "#{window_index} #{window_name}",
        ])?
    } else {
        String::new()
    };
    for (index, window) in &session.windows {
        // The initial shell may already have been named for this repo. Add only
        // genuinely missing windows: a rename or renumber is not a new window.
        if occupied
            .lines()
            .filter_map(|row| row.split_once(' '))
            .any(|(n, label)| n.parse::<u32>() == Ok(*index) || label == window.name)
        {
            continue;
        }
        restored = true;
        let label = literal(&window.name);
        let mut wid = String::new();
        let mut active = None;
        for pane in window.panes.values() {
            let first = id.is_empty();
            let target = format!("{id}:{index}");
            let args = if first {
                vec!["new-session", "-s", &name, "-n", &label]
            } else if wid.is_empty() {
                vec!["new-window", "-t", &target, "-n", &label]
            } else {
                vec!["split-window", "-t", &wid]
            };
            let output = start_pane(&args, pane, replays)?;
            let fields = output.split_whitespace().collect::<Vec<_>>();
            let &[sid, window_id, pid, current] = fields.as_slice() else {
                bail!("missing restored pane IDs")
            };
            if first {
                id = sid.into();
                if current.parse::<u32>()? != *index {
                    tmux_try(&[
                        "move-window",
                        "-s",
                        window_id,
                        "-t",
                        &format!("{id}:{index}"),
                    ])?;
                }
            }
            if !wid.is_empty() {
                tmux_try(&["select-layout", "-t", window_id, "tiled"])?;
            }
            wid = window_id.into();
            if !pane.title.is_empty() {
                tmux_try(&["select-pane", "-t", pid, "-T", &literal(&pane.title)])?;
            }
            if pane.active {
                active = Some(pid.to_owned());
            }
        }
        ensure!(!wid.is_empty(), "missing panes for window {index}");
        if window.panes.len() > 1 && !window.layout.is_empty() {
            tmux_try(&["select-layout", "-t", &wid, "--", &literal(&window.layout)])?;
        }
        if window.automatic_rename {
            tmux_try(&["set-window-option", "-t", &wid, "automatic-rename", "on"])?;
        }
        if let Some(pid) = active {
            tmux_try(&["select-pane", "-t", &pid])?;
            if window.zoomed {
                tmux_try(&["resize-pane", "-Z", "-t", &pid])?;
            }
        }
    }
    ensure!(!id.is_empty(), "no windows");
    if live.is_none() {
        select_windows(&id, session)?;
    }
    Ok(restored.then_some(id))
}

fn start_pane(args: &[&str], pane: &Pane, replays: &mut Vec<TempPath>) -> Result<String> {
    let mut argv = args.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    argv.extend([
        "-dP".into(),
        "-F".into(),
        "#{session_id} #{window_id} #{pane_id} #{window_index}".into(),
    ]);
    let valid_cwd = pane.cwd.is_absolute() && pane.cwd.is_dir();
    let cwd = if valid_cwd {
        pane.cwd.clone()
    } else {
        pane::home()?
    };
    argv.extend(["-c".into(), literal(&cwd.to_string_lossy())]);
    if pane.history.is_empty() && pane.editor.is_none() {
        return Ok(tmux_try(&argv)?);
    }
    let mut file = tempfile::Builder::new()
        .prefix("replay-")
        .tempfile_in(root()?)?;
    serde_json::to_writer(
        &file,
        &(&pane.history, pane.editor.as_ref().filter(|_| valid_cwd)),
    )?;
    file.flush()?;
    let token = file
        .path()
        .file_name()
        .context("missing replay token")?
        .to_string_lossy()
        .into_owned();
    argv.extend([
        std::env::current_exe()?.to_string_lossy().into_owned(),
        "tmux-replay".into(),
        token,
    ]);
    let output = tmux_try(&argv)?;
    replays.push(file.into_temp_path());
    Ok(output)
}

/// A pane's initial process writes history as output, never as input to its shell.
pub fn replay(token: &str) -> Result<()> {
    ensure!(
        token
            .strip_prefix("replay-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())),
        "invalid replay token"
    );
    let path = root()?.join(token);
    let file = File::open(&path)?;
    let (history, editor): (String, Option<Editor>) =
        serde_json::from_reader(BufReader::new(file))?;
    if !history.is_empty() {
        let mut stdout = io::stdout().lock();
        crate::logging::filter(history.as_bytes(), &mut stdout)?;
        writeln!(stdout)?;
        stdout.flush()?;
    }
    fs::remove_file(path)?;
    if let Some(editor) = editor {
        let exe = match editor {
            Editor::Nvim => "nvim",
            Editor::Vim => "vim",
        };
        let mut cmd = crate::selection::popup_command(exe);
        if Path::new("Session.vim").is_file()
            && pane::option(&format!("@resurrect-strategy-{exe}"))? == "session"
        {
            cmd.arg("-S");
        }
        let _ = cmd.status();
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    Err(Command::new(shell).arg("-l").exec().into())
}
