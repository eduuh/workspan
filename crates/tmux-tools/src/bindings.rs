use crate::{pane, selection::popup_command};
use anyhow::{bail, ensure, Context, Result};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use tmux_kit::tmux_try;

fn executable() -> Result<String> {
    std::env::current_exe()?
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid executable path"))
}

pub fn popup(tool: &str, args: &[String]) -> Result<()> {
    let program = if tool == "workspan" {
        executable()?
    } else {
        tool.to_owned()
    };
    let error = popup_command(&program).args(args).exec();
    if error.kind() == io::ErrorKind::NotFound {
        eprintln!("{tool} is not installed (optional). Press Enter to close.");
        io::stdin().read_line(&mut String::new())?;
        std::process::exit(127);
    }
    Err(error.into())
}

pub fn text_popup(id: &str, client: &str, action: &str) -> Result<()> {
    pane::validate(id)?;
    let size = if action == "hints" { "100%" } else { "90%" };
    tmux_try(&[
        "display-popup",
        "-E",
        "-c",
        client,
        "-t",
        id,
        "-w",
        size,
        "-h",
        size,
        &executable()?,
        "tmux",
        action,
        id,
    ])?;
    Ok(())
}

pub fn codespace_diff(cwd: &Path) -> Result<()> {
    ensure!(
        cwd.is_absolute() && cwd.is_dir(),
        "expected a Codespace checkout"
    );
    let git = |args: &[&str]| Command::new("git").current_dir(cwd).args(args).output();
    let head = git(&[
        "symbolic-ref",
        "--quiet",
        "--short",
        "refs/remotes/origin/HEAD",
    ])?;
    let name = String::from_utf8(head.stdout)?;
    let base = if head.status.success() {
        name.trim_end()
    } else {
        "origin/main"
    };
    ensure!(
        base.starts_with("origin/") && !base.chars().any(char::is_control),
        "invalid origin HEAD"
    );
    let range = format!("{base}...HEAD");
    let stat = git(&["diff", "--no-ext-diff", "--shortstat", &range, "--"])?;
    ensure!(stat.status.success(), "cannot compare {range}");
    let text = String::from_utf8_lossy(&stat.stdout);
    if text.trim().is_empty() {
        println!("no committed changes vs {range}");
        let status = Command::new("git")
            .current_dir(cwd)
            .args(["status", "--short"])
            .status()?;
        ensure!(status.success(), "cannot read checkout status");
        println!("Press Enter to close.");
        io::stdin().read_line(&mut String::new())?;
        return Ok(());
    }
    println!("{range}: {}", text.trim());
    let merge = git(&["merge-base", base, "HEAD"])?;
    let hash = std::str::from_utf8(&merge.stdout)?.trim();
    ensure!(
        merge.status.success() && !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid merge base"
    );
    let error = popup_command("nvim")
        .current_dir(cwd)
        .args(["-c", &format!("DiffviewOpen {hash}")])
        .exec();
    Err(error.into())
}

fn revision(cwd: &Path) -> Result<&'static str> {
    let git = |args: &[&str]| Command::new("git").current_dir(cwd).args(args).output();
    let reference = ["origin/main", "main"]
        .into_iter()
        .find(|reference| {
            git(&["rev-parse", "--verify", "--quiet", reference])
                .is_ok_and(|out| out.status.success())
        })
        .context("neither origin/main nor main exists")?;
    let base = git(&["merge-base", reference, "HEAD"])?;
    ensure!(
        base.status.success(),
        "cannot determine merge base with {reference}"
    );
    let base = std::str::from_utf8(&base.stdout)?.trim();
    match git(&["diff", "--no-ext-diff", "--quiet", base])?
        .status
        .code()
    {
        Some(0) => Ok("HEAD~1"),
        Some(1) => Ok(reference),
        _ => bail!("cannot compare working tree with {reference}"),
    }
}

pub fn diff(id: &str, client: Option<&str>) -> Result<()> {
    pane::validate(id)?;
    let info = tmux_try(&[
        "display-message",
        "-p",
        "-t",
        id,
        "#{pane_id} #{pane_current_path}",
    ])?;
    let cwd = info
        .trim_end_matches('\n')
        .strip_prefix(&format!("{id} "))
        .filter(|p| Path::new(p).is_absolute())
        .context("source pane is gone")?;
    let rev = revision(Path::new(cwd))?;
    let exe = executable()?;
    let command = format!("DiffviewOpen {rev}");
    let editor = [
        exe.as_str(),
        "tmux",
        "popup",
        "nvim",
        "--",
        "-c",
        command.as_str(),
    ];
    if pane::option("@bn_diff_float")? == "on"
        && tmux_try(&["display-message", "-p", "#{>=:#{version},3.8}"])?.trim() == "1"
    {
        let title = format!("diff vs {rev}");
        let mut args = vec![
            "new-pane",
            "-O",
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            id,
            "-x",
            "97%",
            "-y",
            "97%",
            "-c",
            "#{pane_current_path}",
            "-T",
            &title,
        ];
        args.extend(editor);
        if let Ok(float) = tmux_try(&args) {
            let float = float.trim();
            pane::validate(float)?;
            tmux_try(&["set-option", "-w", "-t", id, "@bn_diff_pane", float])?;
            tmux_try(&["move-pane", "-P", "centre", "-t", float])?;
            return Ok(());
        }
    }
    let mut args = vec![
        "display-popup",
        "-E",
        "-t",
        id,
        "-w",
        "97%",
        "-h",
        "97%",
        "-d",
        "#{pane_current_path}",
    ];
    if let Some(client) = client {
        args.extend(["-c", client]);
    }
    args.extend(editor);
    tmux_try(&args)?;
    Ok(())
}

pub fn borders() -> Result<()> {
    let rows = tmux_try(&[
        "list-windows",
        "-a",
        "-F",
        "#{window_id} #{m:xx*,#{P:#{?pane_floating_flag,,x}}} #{pane-border-status}",
    ])?;
    for row in rows.lines() {
        let mut fields = row.split_whitespace();
        let (Some(window), Some(split)) = (fields.next(), fields.next()) else {
            continue;
        };
        let desired = if split == "1" { "top" } else { "off" };
        if fields.next() != Some(desired) {
            tmux_try(&[
                "set-window-option",
                "-t",
                window,
                "pane-border-status",
                desired,
            ])?;
        }
    }
    Ok(())
}

fn validate_session(session: &str) -> Result<()> {
    ensure!(
        session
            .strip_prefix('$')
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())),
        "expected a session ID"
    );
    Ok(())
}

pub fn name_session(
    id: &str,
    idle: &[&str],
    resolve: impl FnOnce(&str) -> io::Result<String>,
) -> Result<()> {
    validate_session(id)?;
    let inspect = || {
        tmux_try(&[
            "display-message",
            "-p",
            "-t",
            &format!("{id}:"),
            concat!(
            "#{session_id}\t#{session_name}\t#{session_created}\t#{session_windows}\t",
            "#{window_panes}\t#{pane_id}\t#{pane_current_command}\t#{?pane_start_command,1,0}\t",
            "#{history_size}\t#{pane_pipe}\t#{pane_current_path}"
        ),
        ])
    };
    let snapshot = inspect()?;
    let fields: Vec<_> = snapshot.trim_end_matches('\n').splitn(11, '\t').collect();
    let &[sid, name, created, windows, panes, _, command, explicit, history, pipe, path] =
        fields.as_slice()
    else {
        return Ok(());
    };
    if sid != id || name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    if now.saturating_sub(created.parse()?) > 15 {
        return Ok(());
    }
    let target = resolve(path)?;
    if target.is_empty()
        || target == name
        || target.ends_with(';')
        || target.chars().any(char::is_control)
    {
        return Ok(());
    }
    let sessions = tmux_try(&["list-sessions", "-F", "#{session_id} #{session_name}"])?;
    let Some(owner) = sessions
        .lines()
        .filter_map(|row| row.split_once(' '))
        .find_map(|(sid, label)| (label == target).then_some(sid))
    else {
        tmux_try(&["rename-session", "-t", id, "--", &target.replace('#', "##")])?;
        return Ok(());
    };
    // Only fold an untouched, shell-only session. A numbered session can also
    // be the caller's deliberate home for a long-running command.
    if (windows, panes, explicit, history, pipe) != ("1", "1", "0", "0", "0")
        || !idle.contains(&command)
    {
        return Ok(());
    }
    for client in tmux_try(&["list-clients", "-t", id, "-F", "#{client_name}"])?.lines() {
        tmux_try(&["switch-client", "-c", client, "-t", owner])?;
    }
    if inspect()? == snapshot && tmux_try(&["list-clients", "-t", id])?.is_empty() {
        tmux_try(&["kill-session", "-t", id])?;
    }
    Ok(())
}

pub fn close(session: &str, client: &str) -> Result<()> {
    validate_session(session)?;
    let clients = tmux_try(&["list-clients", "-F", "#{session_id} #{client_name}"])?;
    ensure!(
        clients
            .lines()
            .any(|row| row.split_once(' ') == Some((session, client))),
        "client no longer in that session"
    );
    if tmux_try(&["switch-client", "-c", client, "-l"]).is_err() {
        // Closing the final session has no destination.
        if tmux_try(&["list-sessions", "-F", "#{session_id}"])?
            .lines()
            .count()
            > 1
        {
            tmux_try(&["switch-client", "-c", client, "-n"])?;
        }
    }
    // Never fall back to an untargeted kill: the client just moved.
    tmux_try(&["kill-session", "-t", session])?;
    Ok(())
}
