//! `workspan hook …`: agent hooks that read a Claude or Copilot payload on stdin. They used to be
//! bash+jq scripts in config/workflow/bin; those paths remain as shims that call these.

pub(crate) mod guard;

use serde_json::Value;
use std::io::Read;

/// The hook payload on stdin, or Null when it is missing or not JSON.
fn read_payload() -> Value {
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    serde_json::from_str(&raw).unwrap_or(Value::Null)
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
    args.get("command").and_then(Value::as_str).map(str::to_string)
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
        HookCmd::GuardGit => run_guard_git(),
        HookCmd::Unknown(_) => {}
    }
}

/// `workspan hook guard-git`. Always exits 0: the decision is in the JSON, so the shim can treat
/// any other exit as "this binary can't guard" and fall back to the shell guard.
pub(crate) fn run_guard_git() {
    if let Some(answer) = guard_answer(&read_payload()) {
        println!("{answer}");
    }
}
