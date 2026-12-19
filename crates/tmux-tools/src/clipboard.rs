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
                .find(|path| {
                    path.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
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
            cmd = Command::new(
                installed("pwsh.exe")
                    .or_else(|| installed("powershell.exe"))
                    .unwrap_or_else(|| {
                        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe".into()
                    }),
            );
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
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        && installed(if copy { "wl-copy" } else { "wl-paste" }).is_some()
    {
        cmd = Command::new(if copy { "wl-copy" } else { "wl-paste" });
        if !copy {
            cmd.arg("-n");
        }
    } else if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        && installed("xclip").is_some()
    {
        cmd = Command::new("xclip");
        cmd.args([if copy { "-in" } else { "-o" }, "-selection", "clipboard"]);
    } else {
        bail!("no system clipboard; tmux still copies through OSC 52");
    }
    Ok(cmd)
}

fn is_program(cmd: &Command, name: &str) -> bool {
    std::path::Path::new(cmd.get_program())
        .file_name()
        .is_some_and(|v| v == name)
}

fn windows_copy(text: &str) -> Vec<u8> {
    // clip.exe guesses an OEM code page for byte input without a Unicode BOM.
    std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn windows_paste(bytes: &[u8]) -> Result<Vec<u8>> {
    // Get-Clipboard -Raw writes one extra output record terminator. Keep
    // line breaks actually present in the clipboard, including the final one.
    let text =
        std::str::from_utf8(bytes).context("Windows clipboard is not UTF-8; install win32yank")?;
    let raw = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    Ok(raw.replace("\r\n", "\n").into_bytes())
}

fn copy_system(bytes: &[u8]) -> Result<()> {
    let command = backend(true)?;
    if is_program(&command, "clip.exe") {
        return write(command, &windows_copy(std::str::from_utf8(bytes)?));
    }
    write(command, bytes)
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
        let _ = copy_system(text.as_bytes());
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
        return copy_system(&bytes);
    }
    if let Some(id) = id {
        pane::validate(id)?;
    }
    let mut command = backend(false)?;
    let output = command.output()?;
    ensure!(
        output.status.success(),
        "clipboard read failed: {}",
        output.status
    );
    let text = if is_program(&command, "powershell.exe") || is_program(&command, "pwsh.exe") {
        windows_paste(&output.stdout)?
    } else {
        output.stdout
    };
    match id {
        Some(id) if !text.is_empty() => insert(id, &text)?,
        None => io::stdout().lock().write_all(&text)?,
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_fallback_preserves_unicode_and_clipboard_line_endings() {
        assert_eq!(windows_copy("ø"), [0xff, 0xfe, 0xf8, 0]);
        assert_eq!(
            windows_paste("ø\r\nend\r\n\r\n".as_bytes()).unwrap(),
            "ø\nend\n".as_bytes()
        );
        assert_eq!(windows_paste(b"one line\r\n").unwrap(), b"one line");
    }
}
