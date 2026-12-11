#![allow(
    clippy::panic_in_result_fn,
    reason = "assertions report test failures; Result propagates sandbox setup errors"
)]

//! `workspan hook guard-git` through the real binary: both payload shapes, and exit 0 always,
//! which is what lets the guard-git.sh shim treat any other exit as "fall back to the shell guard".
//! Run with: `cargo test -p bn-e2e --test hook_guard -- --ignored --test-threads=1`

use bn_e2e::Sandbox;
use serde_json::{json, Value};

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn guard_denies_in_each_payload_shape_and_always_exits_zero() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    let claude = json!({"tool_name": "Bash", "tool_input": {"command": "git push -f"}});
    let run = sb.bn_stdin(["hook", "guard-git"], &claude.to_string())?;
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let out: Value = serde_json::from_str(&run.stdout)?;
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");

    let copilot =
        json!({"toolName": "bash", "toolArgs": json!({"command": "git stash"}).to_string()});
    let run = sb.bn_stdin(["hook", "guard-git"], &copilot.to_string())?;
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let out: Value = serde_json::from_str(&run.stdout)?;
    assert_eq!(out["permissionDecision"], "deny");

    let allowed = json!({"tool_name": "Bash", "tool_input": {"command": "git status"}});
    let run = sb.bn_stdin(["hook", "guard-git"], &allowed.to_string())?;
    assert_eq!((run.code, run.stdout.trim()), (Some(0), ""));

    let run = sb.bn_stdin(["hook", "not-yet-invented"], "{}")?;
    assert_eq!(
        run.code,
        Some(64),
        "unknown hooks exit 64, never 2 (block): {}",
        run.stderr
    );
    Ok(())
}
