use crate::{clipboard, pane, selection};
use anyhow::{ensure, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use regex::Regex;
use std::collections::HashSet;
use std::io::{self, Write};
use std::process::Stdio;
use std::sync::LazyLock;
use tmux_kit::tmux_try;

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?P<url>(?:https?|ftp|file)://[^\s<>"']+)"#,
        r#"|(?P<path>(?:[.~\w-]+)?(?:/[\w.~+@%:-]+)+/?|[\w-]+(?:\.[\w-]+)+(?::\d+)*)"#,
        r"|(?P<id>\b(?:[A-Z][\w]*-\d+|[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}|[0-9a-fA-F]{7,64})\b|#\d+)",
    )).expect("valid text pattern")
});

fn candidates<'a>(text: &'a str, filter: &str) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    let mut add = |item: &'a str| {
        if !item.is_empty() && seen.insert(item) {
            items.push(item);
        }
    };
    for line in text.lines().rev() {
        match filter {
            "line" => add(line),
            "word" => {
                for word in line.split_whitespace() {
                    add(word.trim_matches(['(', ')', '[', ']', '\'', '"', ',', ';']));
                }
            }
            _ => {
                for token in TOKENS.captures_iter(line) {
                    if let Some(hit) = token.name(filter) {
                        add(hit.as_str().trim_end_matches([')', ']', ',', ';', '.']));
                    }
                }
            }
        }
    }
    items
}

#[derive(Clone, Copy)]
enum Scope {
    Full,
    WindowFull,
    Recent,
    WindowRecent,
}

impl Scope {
    fn next(self, multiple: bool) -> Self {
        match self {
            Self::Full if multiple => Self::WindowFull,
            Self::Full | Self::WindowFull => Self::Recent,
            Self::Recent if multiple => Self::WindowRecent,
            Self::Recent | Self::WindowRecent => Self::Full,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Full => "history",
            Self::WindowFull => "window history",
            Self::Recent => "recent",
            Self::WindowRecent => "window recent",
        }
    }

    fn capture(self, id: &str, limit: usize) -> Result<String> {
        let window = matches!(self, Self::WindowFull | Self::WindowRecent);
        let full = matches!(self, Self::Full | Self::WindowFull);
        let panes = if window {
            tmux_try(&["list-panes", "-t", id, "-F", "#{pane_id}"])?
        } else {
            String::new()
        };
        let mut text = String::new();
        // Candidates are read backwards, so the trigger pane goes last.
        for pane in panes
            .lines()
            .filter(|p| *p != id)
            .chain(std::iter::once(id))
        {
            pane::validate(pane)?;
            if full {
                text.push_str(&tmux_try(&["capture-pane", "-pJ", "-S", "-", "-t", pane])?);
            } else {
                text.push_str(&recent(pane, limit)?);
            }
        }
        Ok(text)
    }
}

fn recent(id: &str, limit: usize) -> Result<String> {
    let view = tmux_try(&[
        "display-message",
        "-p",
        "-t",
        id,
        "#{scroll_position}:#{pane_height}",
    ])?;
    let (offset, height) = view
        .trim()
        .split_once(':')
        .context("pane viewport unavailable")?;
    let offset = offset.parse::<i64>().unwrap_or(0);
    let bottom = height.parse::<i64>()? - 1 - offset;
    let top = -offset - i64::try_from(limit)?;
    Ok(tmux_try(&[
        "capture-pane",
        "-pJ",
        "-S",
        &top.to_string(),
        "-E",
        &bottom.to_string(),
        "-t",
        id,
    ])?)
}

pub fn extract(id: &str) -> Result<()> {
    pane::validate(id)?;
    let fzf = pane::option("@extrakto_fzf_tool")?;
    let limit = pane::option("@extrakto_history_limit")?
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=1_000_000).contains(n))
        .unwrap_or(2000);
    let mut scope = match pane::option("@extrakto_grab_area")?.as_str() {
        "window full" => Scope::WindowFull,
        "window recent" => Scope::WindowRecent,
        "recent" => Scope::Recent,
        _ => Scope::Full,
    };
    let order = pane::option("@extrakto_filter_order")?;
    let mut filters = order
        .split_whitespace()
        .filter(|name| matches!(*name, "word" | "path" | "url" | "line" | "id"))
        .collect::<Vec<_>>();
    if filters.is_empty() {
        filters.extend(["word", "path", "url", "line"]);
    }
    let mut index = 0;
    let mut query = String::new();
    let mut buffer_only = false;
    let mut help = true;
    loop {
        let filter = filters[index];
        let text = scope.capture(id, limit)?;
        let destination = if buffer_only { "buffer" } else { "OSC52" };
        let header = if help {
            "Enter copy · Tab insert · ^e edit · ^o open · ^f filter · ^g scope · ^t clipboard · ^l help"
        } else {
            ""
        };
        let mut child = selection::popup_command(if fzf.is_empty() { "fzf" } else { &fzf })
            .env_remove("FZF_DEFAULT_OPTS")
            .env_remove("FZF_DEFAULT_OPTS_FILE")
            .args([
                "--multi",
                "--tiebreak=index",
                "--print-query",
                "--expect=enter,tab,ctrl-e,ctrl-o,ctrl-f,ctrl-g,ctrl-t,ctrl-l",
                "--header",
                header,
                "--prompt",
                &format!("{filter} {} {destination} > ", scope.label()),
                "--query",
                &query,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("start fzf")?;
        let written = child
            .stdin
            .take()
            .context("missing fzf stdin")?
            .write_all(candidates(&text, filter).join("\n").as_bytes());
        let output = child.wait_with_output()?;
        if matches!(output.status.code(), Some(1 | 130)) {
            return Ok(());
        }
        ensure!(output.status.success(), "fzf failed: {}", output.status);
        if let Err(error) = written {
            if error.kind() != io::ErrorKind::BrokenPipe {
                return Err(error.into());
            }
        }
        let response = String::from_utf8(output.stdout)?;
        let mut lines = response.lines();
        query = lines.next().unwrap_or_default().into();
        let key = lines.next().unwrap_or_default();
        let value = lines
            .collect::<Vec<_>>()
            .join(if filter == "line" { "\n" } else { " " });
        match key {
            "ctrl-f" => index = (index + 1) % filters.len(),
            "ctrl-g" => {
                let panes = tmux_try(&["list-panes", "-t", id, "-F", "#{pane_id}"])?;
                scope = scope.next(panes.lines().count() > 1);
            }
            "ctrl-t" => buffer_only = !buffer_only,
            "ctrl-l" => help = !help,
            _ if value.is_empty() => return Ok(()),
            "tab" => return clipboard::insert(id, value.as_bytes()),
            "ctrl-e" | "ctrl-o" => {
                let action = if key == "ctrl-e" { "editor" } else { "open" };
                return selection::open(id, action, None, &value, true).map_err(anyhow::Error::msg);
            }
            "enter" | "" => {
                let target = if buffer_only {
                    clipboard::Copy::Buffer
                } else {
                    clipboard::Copy::Osc52
                };
                return clipboard::copy(&value, target);
            }
            _ => return Ok(()),
        }
    }
}

const LETTERS: &[u8] = b"asdfjklghwertyuiopzxcvbnmq";

fn render(text: &str) -> (String, Vec<(String, &str)>) {
    let hits = TOKENS.find_iter(text).collect::<Vec<_>>();
    let mut hints = Vec::new();
    let mut rendered = String::new();
    let mut start = 0;
    let mut width = 1;
    while LETTERS.len().pow(width) < hits.len() {
        width += 1;
    }
    for (number, hit) in hits.iter().enumerate() {
        let value = hit.as_str().trim_end_matches([')', ']', ',', ';', '.']);
        let key = (0..width)
            .rev()
            .map(|i| char::from(LETTERS[number / LETTERS.len().pow(i) % LETTERS.len()]))
            .collect::<String>();
        rendered.push_str(&text[start..hit.start()]);
        rendered.push_str("\x1b[1;30;103m");
        rendered.push_str(&key);
        rendered.push_str("\x1b[0;1m");
        rendered.extend(hit.as_str().chars().skip(key.len()));
        rendered.push_str("\x1b[0m");
        hints.push((key, value));
        start = hit.end();
    }
    rendered.push_str(&text[start..]);
    (rendered, hints)
}

pub fn hints(id: &str) -> Result<()> {
    let text = pane::capture(id, false)?;
    let (rendered, hints) = render(&text);
    if hints.is_empty() {
        return Ok(());
    }
    print!("{rendered}");
    io::stdout().flush()?;
    enable_raw_mode()?;
    let selection = choose(&hints);
    disable_raw_mode()?;
    if let Some(value) = selection? {
        let target = if pane::option("@fingers-use-system-clipboard")? == "1" {
            clipboard::Copy::System
        } else {
            clipboard::Copy::Osc52
        };
        clipboard::copy(value, target)?;
    }
    Ok(())
}

fn choose<'a>(hints: &[(String, &'a str)]) -> Result<Option<&'a str>> {
    let mut input = String::new();
    loop {
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(c) if key.modifiers == KeyModifiers::NONE => input.push(c),
            _ => return Ok(None),
        }
        if let Some((_, value)) = hints.iter().find(|(key, _)| *key == input) {
            return Ok(Some(value));
        }
        if !hints.iter().any(|(key, _)| key.starts_with(&input)) {
            return Ok(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_and_hints_keep_the_literal_source_value() {
        let line = "TASK-12345 /home/me/project.log <https://example.test/path?q=1&x=2>";
        assert_eq!(candidates(line, "path"), ["/home/me/project.log"]);
        let (_, hints) = render(line);
        assert_eq!(
            hints.iter().map(|(_, value)| *value).collect::<Vec<_>>(),
            [
                "TASK-12345",
                "/home/me/project.log",
                "https://example.test/path?q=1&x=2"
            ]
        );
        let many = format!("{line}\n").repeat(20);
        let (_, hints) = render(&many);
        assert_eq!(
            hints.iter().map(|(k, _)| k).collect::<HashSet<_>>().len(),
            60
        );
    }
}
