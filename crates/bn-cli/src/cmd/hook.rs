//! `workspan hook …`: agent hooks that read a Claude or Copilot payload on stdin. They used to be
//! bash+jq scripts in config/workflow/bin; those paths remain as shims that call these.

mod autopush;
pub(crate) mod guard;
mod merge_cleanup;
mod statusline;

use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// `git -C dir args…`, trimmed stdout on success.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `${XDG_STATE_HOME:-~/.local/state}/workspan/<name>.log`, where the hooks have always logged.
fn log_path(name: &str) -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"));
    base.join("workspan").join(format!("{name}.log"))
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Append one timestamped line to a hook's log. Logging must never fail the hook.
fn log_line(name: &str, line: &str) {
    let path = log_path(name);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{} {line}", bn_core::util::now_rfc3339_utc());
    }
}

/// The directory a hooked command ran in. Segments are walked in order: each `cd <dir>` moves it,
/// and the first segment that `triggers` ends the walk (its own `git -C <dir>` wins). None when no
/// segment triggers. Relative paths resolve against the payload's `cwd`; a `cd` to a directory
/// that does not exist (or a quoted one, which the tokenizer blanks) is ignored.
fn command_dir(p: &Value, triggers: impl Fn(&[&str]) -> bool) -> Option<PathBuf> {
    let cmd = payload_command(p)?;
    let code = guard::code_only(&cmd);
    let mut dir = p
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())?;
    let resolve = |from: &Path, d: &str| -> Option<PathBuf> {
        let to = match d.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                home().join(rest.trim_start_matches('/'))
            }
            _ => from.join(d),
        };
        to.canonicalize().ok().filter(|d| d.is_dir())
    };
    for seg in guard::segments(&code) {
        let words: Vec<&str> = seg.split_whitespace().collect();
        if triggers(&words) {
            if let Some(i) = words.iter().position(|w| *w == "-C") {
                if let Some(d) = words.get(i + 1).and_then(|d| resolve(&dir, d)) {
                    dir = d;
                }
            }
            return Some(dir);
        }
        if let ["cd", d, ..] = words.as_slice() {
            if let Some(d) = resolve(&dir, d) {
                dir = d;
            }
        }
    }
    None
}

/// The hook payload on stdin: Ok(Null) when there is none, Err when it is there but unreadable.
fn try_read_payload() -> Result<Value, ()> {
    let mut raw = Vec::new();
    std::io::stdin().read_to_end(&mut raw).map_err(|_| ())?;
    if raw.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_str(&String::from_utf8_lossy(&raw)).map_err(|_| ())
}

/// The payload for hooks that act after the fact: anything unreadable means do nothing.
fn read_payload() -> Value {
    try_read_payload().unwrap_or(Value::Null)
}

/// The shell command a payload carries: Claude's `tool_input.command`, or Copilot's
/// `toolArgs.command`, where `toolArgs` is a JSON string or an object.
fn payload_command(p: &Value) -> Option<String> {
    if let Some(c) = p.pointer("/tool_input/command").and_then(Value::as_str) {
        return Some(c.to_string());
    }
    let args = p.get("toolArgs")?;
    let args = match args.as_str() {
        Some(s) => serde_json::from_str(s).ok()?,
        None => args.clone(),
    };
    args.get("command")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The deny decision in the payload's own shape: Copilot sends `toolName`, Claude `tool_name`.
fn deny_json(p: &Value, reason: &str) -> Value {
    let msg = format!("Blocked by workspan guard: {reason}. Ask the user, or set BN_GUARD_OFF=1 for an approved run.");
    if p.get("toolName").is_some() {
        serde_json::json!({ "permissionDecision": "deny", "permissionDecisionReason": msg })
    } else {
        serde_json::json!({ "hookSpecificOutput": {
            "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": msg
        }})
    }
}

/// The guard's whole answer for one payload: Some(decision JSON) to deny, None to allow.
pub(crate) fn guard_answer(p: &Value) -> Option<Value> {
    if std::env::var("BN_GUARD_OFF").as_deref() == Ok("1") {
        return None;
    }
    let cmd = payload_command(p)?;
    guard::decide(&cmd).map(|reason| deny_json(p, reason))
}

pub(crate) fn run(action: crate::cli::HookCmd) {
    use crate::cli::HookCmd;
    match action {
        HookCmd::SessionStart => {
            let Ok(exe) = std::env::current_exe() else {
                return;
            };
            for args in [["doctor", "--brief"], ["agent", "live"]] {
                if let Ok(out) = Command::new(&exe).args(args).output() {
                    let message = String::from_utf8_lossy(&out.stdout);
                    if !message.trim().is_empty() {
                        eprintln!("[workspan] {}", message.trim_end());
                    }
                }
            }
        }
        HookCmd::GuardGit => run_guard_git(),
        HookCmd::Autopush { push: None } => autopush::run(&read_payload()),
        HookCmd::Autopush { push: Some(dir) } => autopush::push(&dir),
        HookCmd::MergeCleanup => merge_cleanup::run(&read_payload()),
        HookCmd::Statusline => statusline::run(&read_payload()),
        HookCmd::DraftPrNudge => {
            let dir = std::env::var_os("CLAUDE_PROJECT_DIR")
                .map(PathBuf::from)
                .or_else(|| std::env::current_dir().ok());
            if let Some(line) = dir.and_then(|d| crate::cmd::pr_draft::nudge_line(&d)) {
                println!("{line}");
            }
        }
        HookCmd::Unknown(_) => std::process::exit(64),
    }
}

/// `workspan hook guard-git`. Always exits 0: the decision is in the JSON, so the shim can treat
/// any other exit as "this binary can't guard" and fall back to the shell guard.
pub(crate) fn run_guard_git() {
    // A payload it cannot read must not read as "allow": exit non-zero so the shim's shell guard
    // judges it instead.
    let Ok(payload) = try_read_payload() else {
        std::process::exit(3);
    };
    if let Some(answer) = guard_answer(&payload) {
        println!("{answer}");
    }
}

#[cfg(test)]
mod tests {
    use super::command_dir;
    use serde_json::json;

    #[test]
    fn the_dir_is_the_last_cd_before_the_trigger_not_any_later_one() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("a")).unwrap();
        std::fs::create_dir_all(t.path().join("b")).unwrap();
        let a = t.path().join("a").canonicalize().unwrap();
        let b = t.path().join("b").canonicalize().unwrap();
        let cwd = t.path().to_str().unwrap();
        let pick = |c: &str| {
            let p = json!({"tool_name": "Bash", "tool_input": {"command": c}, "cwd": cwd});
            command_dir(&p, |w| w.first() == Some(&"go"))
        };
        assert_eq!(pick("cd a && go; cd b"), Some(a.clone()));
        assert_eq!(pick("cd a && cd ../b && go"), Some(b));
        assert_eq!(pick("go -C a"), Some(a));
        assert_eq!(pick("echo \"cd b\" && go"), Some(t.path().to_path_buf()));
        assert_eq!(pick("cd missing && go"), Some(t.path().to_path_buf()));
        assert_eq!(pick("cd a"), None);
    }
}
