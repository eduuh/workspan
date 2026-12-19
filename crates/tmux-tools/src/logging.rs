//! A pane has just one output pipe. Only toggle it off if we own it.
use crate::pane;
use anyhow::{ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use tmux_kit::tmux_try;

const MARKER: &str = "@bn_logging_file";

// A pane option may outlive a crashed recorder. A stale path alone must never
// authorize stopping a different program's pipe.
fn owns_pipe(id: &str, path: &Path) -> Result<bool> {
    if path.parent().is_none_or(|dir| !dir.is_absolute())
        || path.parent() != Some(directory("toggle")?.as_path())
        || !path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with(&format!("tmux-{id}-")) && s.ends_with(".log"))
        || !path.symlink_metadata().is_ok_and(|m| m.is_file())
    {
        return Ok(false);
    }
    let file = File::open(path)?;
    Ok(matches!(
        file.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ))
}

fn directory(action: &str) -> Result<PathBuf> {
    let key = match action {
        "screen" => "@screen-capture-path",
        "history" | "times" => "@save-complete-history-path",
        _ => "@logging-path",
    };
    let path = pane::option(key)?;
    let dir = if path.is_empty() {
        pane::home()?.join(".local/state/bn/tmux-logs")
    } else {
        path.into()
    };
    pane::private_dir(&dir)?;
    Ok(dir)
}

fn message(id: &str, text: &str) -> Result<()> {
    tmux_try(&["display-message", "-l", "-t", id, "--", text])?;
    Ok(())
}

pub fn run(id: &str, action: &str, stamp: Option<&str>) -> Result<()> {
    pane::validate(id)?;
    if action == "record" {
        let stamp = stamp.context("missing recording timestamp")?;
        ensure!(
            stamp
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'T' | b'-')),
            "invalid timestamp"
        );
        let path = directory(action)?.join(format!("tmux-{id}-{stamp}.log"));
        let mut file = create(&path)?;
        file.lock()?;
        tmux_try(&[
            "set-option",
            "-p",
            "-t",
            id,
            MARKER,
            &path.to_string_lossy(),
        ])?;
        let result = filter(io::stdin().lock(), &mut file);
        if tmux_try(&["show-option", "-pqv", "-t", id, MARKER])
            .is_ok_and(|v| v.trim_end() == path.to_string_lossy())
        {
            let _ = tmux_try(&["set-option", "-pu", "-t", id, MARKER]);
        }
        return Ok(result?);
    }
    let status = tmux_try(&[
        "display-message",
        "-p",
        "-t",
        id,
        "#{pane_id} #{pane_pipe} %Y%m%dT%H%M%S",
    ])?;
    let (pipe, time) = status
        .trim_end()
        .strip_prefix(&format!("{id} "))
        .and_then(|s| s.split_once(' '))
        .context("pane is gone")?;
    if action == "toggle" && pipe == "1" {
        let path = tmux_try(&["show-option", "-pqv", "-t", id, MARKER])?;
        ensure!(
            owns_pipe(id, Path::new(path.trim_end()))?,
            "this pane already has an output pipe; not replacing it"
        );
        tmux_try(&["pipe-pane", "-t", id])?;
        tmux_try(&["set-option", "-pqu", "-t", id, MARKER])?;
        return message(id, &format!("Ended logging to {}", path.trim_end()));
    }
    let stamp = format!("{time}-{}", std::process::id());
    let prefix = match action {
        "screen" => "tmux-screen",
        "history" => "tmux-history",
        "times" => "tmux-history-times",
        _ => "tmux",
    };
    let path = directory(action)?.join(format!("{prefix}-{id}-{stamp}.log"));
    if action != "toggle" {
        let text = if action == "times" {
            tmux_try(&["capture-pane", "-IJp", "-S", "-", "-E", "-", "-t", id])?
        } else {
            pane::capture(id, action == "history")?
        };
        writeln!(create(&path)?, "{}", text.trim_end_matches('\n'))?;
        return message(id, &format!("Saved {action} to {}", path.display()));
    }
    // pipe-pane takes a single command string. Neither the output path nor pane data
    // crosses this boundary; tmux itself supplies the target ID.
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .context("invalid executable path")?
        .replace('\'', "'\\''")
        .replace('#', "##")
        .replace('%', "%%");
    let command = format!("'{exe}' tmux-log record '#{{pane_id}}' {stamp}");
    tmux_try(&["pipe-pane", "-o", "-t", id, &command])?;
    message(id, &format!("Started logging to {}", path.display()))
}

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
}

// Escape sequences can straddle any two reads. Keep just printable bytes and whitespace.
pub(crate) fn filter(mut input: impl Read, mut output: impl Write) -> io::Result<()> {
    enum State {
        Text,
        Escape,
        Csi,
        String,
        StringEscape,
    }
    use State::*;
    let mut state = Text;
    let mut bytes = [0; 8192];
    loop {
        let n = input.read(&mut bytes)?;
        if n == 0 {
            return Ok(());
        }
        let mut kept = 0;
        for i in 0..n {
            state = match (state, bytes[i]) {
                (StringEscape, b'\\') | (String, 7) => Text,
                (String, 27) => StringEscape,
                (String | StringEscape, _) => String,
                (_, 27) => Escape,
                (Escape, b'[') => Csi,
                (Escape, b']' | b'P' | b'_' | b'^') => String,
                (Csi, 0x40..=0x7e) | (Escape, _) => Text,
                (Csi, _) => Csi,
                (Text, byte) => {
                    if matches!(byte, b'\n' | b'\t' | 32..=126 | 128..=255) {
                        bytes[kept] = byte;
                        kept += 1;
                    }
                    Text
                }
            };
        }
        output.write_all(&bytes[..kept])?;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn filters_color_and_terminal_titles_across_reads() {
        let mut input = vec![b'x'; 8191];
        input.extend_from_slice(b"\x1b[31mred\x1b[0m\r\n\x1b]0;title\x1b\\end");
        let mut output = Vec::new();
        super::filter(&input[..], &mut output).unwrap();
        assert_eq!(&output[8191..], b"red\nend");
    }
}
