use crate::pane;
use anyhow::{bail, ensure, Context, Result};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tmux_kit::{tmux_command, tmux_try};

fn installed(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn backend(copy: bool) -> Result<Command> {
    let mut cmd;
    if std::fs::read_to_string("/proc/version")
        .is_ok_and(|s| s.to_lowercase().contains("microsoft"))
    {
        if let Some(yank) = installed("win32yank.exe").or_else(|| {
            std::fs::read_dir("/mnt/c/Users")
                .ok()?
                .flatten()
                .map(|user| user.path().join("scoop/shims/win32yank.exe"))
                .find(|path| path.is_file())
        }) {
            cmd = Command::new(yank);
            cmd.args(if copy {
                ["-i", "--crlf"]
            } else {
                ["-o", "--lf"]
            });
        } else if copy {
            cmd = Command::new(
                installed("clip.exe").unwrap_or_else(|| "/mnt/c/Windows/System32/clip.exe".into()),
            );
        } else {
            cmd = Command::new(installed("powershell.exe").unwrap_or_else(|| {
                "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe".into()
            }));
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-Clipboard",
                "-Raw",
            ]);
        }
    } else if cfg!(target_os = "macos") {
        cmd = Command::new(if copy { "pbcopy" } else { "pbpaste" });
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() && installed("wl-copy").is_some() {
        cmd = Command::new(if copy { "wl-copy" } else { "wl-paste" });
        if !copy {
            cmd.arg("-n");
        }
    } else if std::env::var_os("DISPLAY").is_some() && installed("xclip").is_some() {
        cmd = Command::new("xclip");
        cmd.args([if copy { "-in" } else { "-o" }, "-selection", "clipboard"]);
    } else {
        bail!("no system clipboard; tmux still copies through OSC 52");
    }
    Ok(cmd)
}

fn write(mut command: Command, text: &[u8]) -> Result<()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let result = child
        .stdin
        .take()
        .context("missing clipboard stdin")?
        .write_all(text);
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "clipboard write failed: {status}");
    Ok(())
}

pub(crate) enum Copy {
    Buffer,
    Osc52,
    System,
}

pub(crate) fn copy(text: &str, target: Copy) -> Result<()> {
    let command = match target {
        Copy::Buffer => tmux_command(&["load-buffer", "-"]),
        Copy::Osc52 | Copy::System => tmux_command(&["load-buffer", "-w", "-"]),
    };
    write(command, text.as_bytes())?;
    if matches!(target, Copy::System) {
        if let Ok(cmd) = backend(true) {
            let _ = write(cmd, text.as_bytes());
        }
    }
    Ok(())
}

pub(crate) fn insert(id: &str, text: &[u8]) -> Result<()> {
    pane::validate(id)?;
    let name = format!("workspan-paste-{}", std::process::id());
    write(tmux_command(&["load-buffer", "-b", &name, "-"]), text)?;
    if let Err(error) = tmux_try(&["paste-buffer", "-p", "-d", "-b", &name, "-t", id]) {
        let _ = tmux_try(&["delete-buffer", "-b", &name]);
        return Err(error.into());
    }
    Ok(())
}

pub fn run(action: &str, id: Option<&str>) -> Result<()> {
    if action == "copy" {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes)?;
        return write(backend(true)?, &bytes);
    }
    let id = id.context("paste requires a pane ID")?;
    pane::validate(id)?;
    let mut output = backend(false)?.output()?;
    ensure!(
        output.status.success(),
        "clipboard read failed: {}",
        output.status
    );
    output.stdout.retain(|b| *b != b'\r');
    if !output.stdout.is_empty() {
        insert(id, &output.stdout)?;
    }
    Ok(())
}
