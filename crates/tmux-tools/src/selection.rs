//! Text from copy mode is data, never a shell command or keystrokes in the source pane.
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use tmux_kit::tmux_try;

// Direct popup argv bypasses interactive shell initialization. Keep PATH
// precedence while making user-installed fzf and nvim available to the server.
pub(crate) fn popup_command(program: &str) -> Command {
    let mut command = Command::new(program);
    let mut paths = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(Path::new(&home).join(".local/bin"));
        paths.push(Path::new(&home).join(".bin"));
    }
    for directory in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"] {
        paths.push(directory.into());
    }
    if let Ok(path) = std::env::join_paths(paths) {
        command.env("PATH", path);
    }
    command
}

fn url(value: &str) -> bool {
    value.split_once(':').is_some_and(|(scheme, rest)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
            && !(scheme.len() == 1 && rest.starts_with(['/', '\\']))
    })
}

fn target(action: &str, text: &str, engine: Option<&str>, cwd: &Path) -> Result<String, String> {
    if text.trim().is_empty()
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err("empty selection or unexpected control character".into());
    }
    if action == "search" {
        let prefix = engine.ok_or("missing search URL")?;
        let host = prefix
            .strip_prefix("https://")
            .or_else(|| prefix.strip_prefix("http://"))
            .and_then(|s| s.split(['/', '#', '?']).next())
            .unwrap_or("");
        if host.is_empty() || prefix.chars().any(char::is_whitespace) {
            return Err("expected an HTTP(S) search prefix".into());
        }
        let mut encoded = prefix.to_owned();
        for b in text.trim().bytes() {
            match b {
                b' ' => encoded.push('+'),
                b'-' | b'_' | b'.' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
                    encoded.push(char::from(b))
                }
                _ => encoded.push_str(&format!("%{b:02X}")),
            }
        }
        return Ok(encoded);
    }
    if text.contains(['\r', '\n']) {
        return Err("select a single line".into());
    }
    let text = text.trim();
    if url(text) {
        if action == "editor" {
            return Err("select a file, not a URL".into());
        }
        return Ok(text.into());
    }
    let path = if text == "~" || text.starts_with("~/") {
        let home = std::env::var_os("HOME").ok_or("no home directory")?;
        Path::new(&home).join(text.trim_start_matches('~').trim_start_matches('/'))
    } else {
        cwd.join(text)
    };
    Ok(path.to_string_lossy().into_owned())
}

pub fn run(pane: &str, action: &str, engine: Option<&str>) -> Result<(), String> {
    if pane
        .strip_prefix('%')
        .is_none_or(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("invalid pane ID".into());
    }
    let mut selection = String::new();
    io::stdin()
        .read_to_string(&mut selection)
        .map_err(|e| e.to_string())?;
    open(pane, action, engine, &selection, false)
}

pub(crate) fn open(
    pane: &str,
    action: &str,
    engine: Option<&str>,
    selection: &str,
    in_popup: bool,
) -> Result<(), String> {
    let info = tmux_try(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{pane_id}\t#{pane_current_path}",
    ])
    .map_err(|e| e.to_string())?;
    let cwd = info
        .trim_end_matches('\n')
        .strip_prefix(&format!("{pane}\t"))
        .filter(|p| Path::new(p).is_absolute())
        .ok_or("source pane is gone")?;
    let value = target(action, selection, engine, Path::new(cwd))?;
    if action == "editor" && in_popup {
        // tmux allows only one popup per client. Reuse the terminal fzf vacated.
        let status = popup_command("nvim")
            .current_dir(cwd)
            .args(["--", &value])
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("nvim exited with {status}"));
        }
    } else if action == "editor" {
        tmux_try(&[
            "display-popup",
            "-E",
            "-t",
            pane,
            "-d",
            cwd,
            "-w",
            "90%",
            "-h",
            "90%",
            "nvim",
            "--",
            &value,
        ])
        .map_err(|e| e.to_string())?;
    } else {
        let out = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .current_dir(cwd)
            .args(["open", "--", &value])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() == value {
            return Err("no platform opener available".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_stays_literal_in_files_and_is_encoded_in_searches() {
        let dir = Path::new("/project");
        assert_eq!(
            target("editor", "a; b", None, dir).unwrap(),
            "/project/a; b"
        );
        assert!(target("editor", "https://example.org", None, dir).is_err());
        assert_eq!(
            target("search", "a & b", Some("https://example.org/?q="), dir).unwrap(),
            "https://example.org/?q=a+%26+b"
        );
    }
}
