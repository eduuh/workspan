#![allow(
    clippy::panic_in_result_fn,
    reason = "assertions report test failures; Result propagates sandbox setup errors"
)]

//! Message ids, asks and replies, through the real CLI in a sandbox. Typing into a pane needs a
//! live harness TUI (the confirm loop waits for its spinner), so these cover what happens around
//! it: a repeat is not typed twice, a reply reaches a waiting ask, and an ask that cannot be
//! delivered yet keeps its id in the outbox.
//! Run with: `cargo test -p bn-e2e --test agent_ask -- --ignored --test-threads=1`

use bn_e2e::Sandbox;
use serde_json::Value;

fn envelope(stdout: &str) -> anyhow::Result<Value> {
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .ok_or_else(|| anyhow::anyhow!("no JSON in {stdout:?}"))?;
    Ok(serde_json::from_str(line)?)
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn a_message_this_machine_already_typed_is_not_typed_again() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    std::fs::create_dir_all(sb.path("state"))?;
    std::fs::write(sb.path("state/msg-seen"), "m1-1-1\n")?;
    let run = sb.workspan([
        "agent",
        "msg",
        "nobody:here",
        "hi",
        "--from",
        "a:b",
        "--id",
        "m1-1-1",
        "--json",
    ])?;
    let v = envelope(&run.stdout)?;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["duplicate"], true, "{v}");
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn a_reply_goes_to_the_ask_that_is_waiting_for_it() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    std::fs::create_dir_all(sb.path("state/msg-wait"))?;
    std::fs::write(
        sb.path("state/msg-asks.jsonl"),
        "{\"id\":\"m2-2-2\",\"from\":\"a:asker\"}\n",
    )?;
    // This test process stands in for the `workspan agent ask --wait` that is blocked on it.
    std::fs::write(
        sb.path("state/msg-wait/m2-2-2"),
        std::process::id().to_string(),
    )?;

    let run = sb.workspan(["agent", "reply", "m2-2-2", "port 8080", "--json"])?;
    let v = envelope(&run.stdout)?;
    assert_eq!(v["data"]["handed_to_wait"], "m2-2-2", "{v}\n{}", run.stderr);
    let reply: Value = serde_json::from_str(&std::fs::read_to_string(
        sb.path("state/msg-wait/m2-2-2.reply"),
    )?)?;
    assert_eq!(reply["text"], "port 8080");

    let unknown = sb.workspan(["agent", "reply", "m9-9-9", "x", "--json"])?;
    assert_eq!(
        envelope(&unknown.stdout)?["error"]["code"],
        "unknown_ask",
        "{}",
        unknown.stdout
    );
    Ok(())
}

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn an_ask_that_cannot_land_yet_keeps_its_id_in_the_outbox() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    let run = sb.workspan([
        "agent",
        "ask",
        "nobody:here",
        "which port?",
        "--from",
        "a:b",
        "--json",
    ])?;
    let v = envelope(&run.stdout)?;
    assert_eq!(v["ok"], true, "{v}\n{}", run.stderr);
    let id = v["data"]["id"].as_str().unwrap_or_default().to_string();
    assert!(
        id.starts_with('m') && v["data"]["parked"].is_string(),
        "{v}"
    );

    let outbox = std::fs::read_to_string(sb.path("state/msg-outbox.jsonl"))?;
    let parked: Value = serde_json::from_str(outbox.lines().last().unwrap_or("{}"))?;
    assert_eq!(parked["wire"]["id"], id.as_str(), "{outbox}");
    assert_eq!(parked["wire"]["ask"], true, "{outbox}");
    Ok(())
}
