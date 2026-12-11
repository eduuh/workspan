//! What travels with a peer message besides its text: an id, and whether it asks or answers.
//!
//! The id is minted once, by the machine that sends, and rides every hop: the relay to another
//! machine, the outbox's retries. The machine that types it into a pane remembers it, so a retry
//! after a delivery whose confirmation was lost on the way back is not typed twice.
//!
//! An ask records who asked on the machine that delivers it, so `workspan agent reply <id>` there
//! needs only the id. A reply to an ask whose sender is still blocked in `workspan agent ask
//! --wait` is handed to that waiter instead of being typed into its pane.

use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Wire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The message asks for an answer through `workspan agent reply`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask: bool,
    /// The message answers the ask with this id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

impl Wire {
    /// The hidden `workspan agent msg` flags that carry it to the next hop.
    pub(crate) fn args(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(id) = &self.id {
            out.extend(["--id".to_string(), id.clone()]);
        }
        if self.ask {
            out.push("--ask".to_string());
        }
        if let Some(r) = &self.reply_to {
            out.extend(["--reply-to".to_string(), r.clone()]);
        }
        out
    }

    /// The line typed into the receiving pane. One line, like every peer message.
    pub(crate) fn line(&self, sender: &str, text: &str) -> String {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        match (&self.reply_to, self.ask, &self.id) {
            (Some(r), _, _) => format!("[workspan reply from {sender} to {r}] {text}"),
            (None, true, Some(id)) => format!(
                "[workspan ask from {sender} id={id}] {text} — answer: workspan agent reply {id} \"<your answer>\""
            ),
            _ => super::peer_envelope(sender, &text),
        }
    }
}

/// A fresh message id: unique across machines without coordination (time, process, clock noise).
pub(crate) fn new_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("m{}-{}-{}", now.as_secs(), std::process::id(), now.subsec_nanos() % 100_000)
}

/// An id is a message id we minted: nothing that could reach a path or a shell oddly.
pub(crate) fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn state(name: &str) -> PathBuf {
    bn_core::resolver::state_dir().join(name)
}

/// Lines of `name` (a small append-only log), newest last.
fn read_lines(name: &str) -> Vec<String> {
    std::fs::read_to_string(state(name))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Append `line`, keeping the newest `keep` lines.
fn append_line(name: &str, line: &str, keep: usize) {
    let mut lines = read_lines(name);
    lines.push(line.to_string());
    let start = lines.len().saturating_sub(keep);
    let _ = std::fs::write(state(name), lines[start..].join("\n") + "\n");
}

const SEEN: &str = "msg-seen";
const ASKS: &str = "msg-asks.jsonl";

/// This machine already typed the message with this id into a pane.
pub(crate) fn seen(id: &str) -> bool {
    read_lines(SEEN).iter().any(|l| l == id)
}

pub(crate) fn mark_seen(id: &str) {
    append_line(SEEN, id, 2000);
}

const SENT: &str = "msg-sent";
const RECEIVED: &str = "msg-received";
/// How far back a sender's recipients count toward the fan-out cap.
const FANOUT_WINDOW_SECS: u64 = 600;
/// Distinct agents one sender may start talking to inside the window. A third is refused: an agent
/// announcing something to every live session is how unrelated sessions got interrupted.
const FANOUT_MAX: usize = 2;

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// `sender` messaged `target`, sent from this machine.
pub(crate) fn record_sent(sender: &str, target: &str) {
    let line = format!("{}\t{}\t{}", now_secs(), super::normalize_target(sender), super::normalize_target(target));
    append_line(SENT, &line, 2000);
}

/// A message from `from` was typed into `to`'s pane on this machine.
pub(crate) fn record_received(from: &str, to: &str) {
    let line = format!("{}\t{}", super::normalize_target(from), super::normalize_target(to));
    append_line(RECEIVED, &line, 2000);
}

/// `sender` messaging `target` now would be its third new recipient in the window, and `target`
/// never wrote to it first.
pub(crate) fn over_fanout(sender: &str, target: &str) -> bool {
    over_fanout_in(&read_lines(SENT), &read_lines(RECEIVED), sender, target, now_secs())
}

fn over_fanout_in(sent: &[String], received: &[String], sender: &str, target: &str, now: u64) -> bool {
    let (sender, target) = (super::normalize_target(sender), super::normalize_target(target));
    if received.iter().any(|l| l.split_once('\t') == Some((target.as_str(), sender.as_str()))) {
        return false;
    }
    let mut recent: Vec<&str> = sent
        .iter()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let at: u64 = f.next()?.parse().ok()?;
            (f.next()? == sender && now.saturating_sub(at) <= FANOUT_WINDOW_SECS).then_some(f.next()?)
        })
        .collect();
    recent.sort_unstable();
    recent.dedup();
    !recent.contains(&target.as_str()) && recent.len() >= FANOUT_MAX
}

/// Remember who sent the ask `id`, for `workspan agent reply`.
pub(crate) fn record_ask(id: &str, from: &str) {
    let line = serde_json::json!({ "id": id, "from": from }).to_string();
    append_line(ASKS, &line, 500);
}

/// Who sent the ask `id` to this machine.
pub(crate) fn asker_of(id: &str) -> Option<String> {
    read_lines(ASKS).iter().rev().find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        (v["id"].as_str() == Some(id)).then(|| v["from"].as_str().map(str::to_string))?
    })
}

fn wait_path(id: &str) -> PathBuf {
    state("msg-wait").join(id)
}

fn reply_path(id: &str) -> PathBuf {
    state("msg-wait").join(format!("{id}.reply"))
}

/// Mark the ask `id` as awaited by this process.
pub(crate) fn start_waiting(id: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(state("msg-wait"))?;
    std::fs::write(wait_path(id), std::process::id().to_string())
}

pub(crate) fn stop_waiting(id: &str) {
    let _ = std::fs::remove_file(wait_path(id));
    let _ = std::fs::remove_file(reply_path(id));
}

/// A live process is blocked on the ask `id`.
pub(crate) fn awaited(id: &str) -> bool {
    std::fs::read_to_string(wait_path(id))
        .ok()
        .and_then(|pid| pid.trim().parse::<u32>().ok())
        .is_some_and(|pid| {
            std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
}

/// Hand a reply to the waiter of `id`.
pub(crate) fn hand_reply(id: &str, from: &str, text: &str) -> std::io::Result<()> {
    let body = serde_json::json!({ "from": from, "text": text }).to_string();
    let tmp = reply_path(id).with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, reply_path(id))
}

/// The reply handed to the waiter of `id`, if one has come: `(from, text)`.
pub(crate) fn take_reply(id: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(reply_path(id)).ok()?).ok()?;
    Some((v["from"].as_str()?.to_string(), v["text"].as_str()?.to_string()))
}

fn fail(code: &str, msg: &str, as_json: bool) -> ! {
    if as_json {
        println!("{}", crate::Envelope::failure("agent_ask", code, msg).to_json());
    } else {
        eprintln!("workspan agent: {msg}");
    }
    std::process::exit(1);
}

/// `workspan agent ask`: deliver `text` as an ask, then (with `wait`) block for the answer.
pub(crate) fn emit_ask(target: &str, text: &str, from: Option<&str>, wait: Option<u64>, as_json: bool) {
    let id = new_id();
    if wait.is_some() && start_waiting(&id).is_err() {
        fail("state", "could not record the wait", as_json);
    }
    // Delivered by `workspan agent msg` itself (it exits the process), so every routing, relay and
    // outbox rule applies unchanged.
    let exe = std::env::current_exe().unwrap_or_else(|_| "workspan".into());
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["agent", "msg", target, "--json", "--ask", "--id", &id]);
    if let Some(f) = from {
        cmd.args(["--from", f]);
    }
    let out = cmd.arg("--").arg(text).stdin(std::process::Stdio::null()).output();
    let env = out.as_ref().ok().and_then(|o| {
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .rev()
            .find_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
    });
    let Some(env) = env.clone().filter(|v| v["ok"].as_bool() == Some(true)) else {
        stop_waiting(&id);
        let why = env
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
            .unwrap_or_else(|| "the ask could not be sent".into());
        fail("ask_failed", &why, as_json);
    };
    let parked = env["data"]["parked"].as_str().map(str::to_string);
    let Some(secs) = wait else {
        if as_json {
            let data = serde_json::json!({ "id": id, "to": target, "text": text, "parked": parked });
            println!("{}", crate::Envelope::success("agent_ask", data).to_json());
        } else {
            println!("? {target} ({id}): {text}");
            println!("  the answer will be typed into this pane as [workspan reply from {target} to {id}]");
        }
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if let Some((by, answer)) = take_reply(&id) {
            stop_waiting(&id);
            if as_json {
                let data = serde_json::json!({ "id": id, "to": target, "answered": true, "from": by, "answer": answer });
                println!("{}", crate::Envelope::success("agent_ask", data).to_json());
            } else {
                println!("{by}: {answer}");
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    stop_waiting(&id);
    fail(
        "no_answer",
        &format!("no answer from {target} in {secs}s; it will be typed into this pane when it comes ({id})"),
        as_json,
    );
}

/// `workspan agent reply <id>`: answer the ask `id` that was delivered on this machine.
pub(crate) fn emit_reply(cfg: &crate::Config, id: &str, text: &str, as_json: bool) {
    if !plain_id(id) {
        fail("bad_id", "an ask id is letters, digits and dashes", as_json);
    }
    let Some(asker) = asker_of(id) else {
        fail("unknown_ask", &format!("no ask {id} was delivered on this machine"), as_json);
    };
    let wire = Wire {
        id: None,
        ask: false,
        reply_to: Some(id.to_string()),
    };
    super::emit_agent_msg(cfg, &asker, text, None, wire, false, as_json);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fanout_caps_new_recipients_but_not_replies_or_repeats() {
        let sent: Vec<String> = ["1000\tws:a\tws:b", "1000\tws:a\tws:c", "1\tws:a\tws:old"]
            .iter()
            .map(|l| l.to_string())
            .collect();
        let received = vec!["ws:d\tws:a".to_string()];
        let over = |target| over_fanout_in(&sent, &received, "ws:a", target, 1100);
        assert!(over("ws:e"), "a third new recipient in the window is refused");
        assert!(!over("ws:b"), "an agent already in the conversation is not new");
        assert!(!over("ws:d"), "an agent that wrote first can be answered");
        assert!(!over_fanout_in(&sent, &received, "ws:a", "ws:e", 5000), "the window expires");
    }

    #[test]
    fn the_wire_rides_as_hidden_flags() {
        let w = Wire {
            id: Some("m1-2-3".into()),
            ask: true,
            reply_to: None,
        };
        assert_eq!(w.args(), ["--id", "m1-2-3", "--ask"]);
        let r = Wire {
            id: Some("m4".into()),
            ask: false,
            reply_to: Some("m1-2-3".into()),
        };
        assert_eq!(r.args(), ["--id", "m4", "--reply-to", "m1-2-3"]);
        assert!(Wire::default().args().is_empty());
    }

    #[test]
    fn an_ask_says_how_to_answer_and_a_reply_names_the_ask() {
        let ask = Wire {
            id: Some("m1".into()),
            ask: true,
            reply_to: None,
        };
        assert_eq!(
            ask.line("bn:coord", "which\n port?"),
            "[workspan ask from bn:coord id=m1] which port? — answer: workspan agent reply m1 \"<your answer>\""
        );
        let reply = Wire {
            id: Some("m2".into()),
            ask: false,
            reply_to: Some("m1".into()),
        };
        assert_eq!(reply.line("bn:feat", "8080"), "[workspan reply from bn:feat to m1] 8080");
        let msg = Wire {
            id: Some("m3".into()),
            ..Wire::default()
        };
        assert!(msg.line("bn:a", "hi").starts_with("[workspan msg from bn:a] hi"));
    }

    #[test]
    fn ids_are_plain_and_differ() {
        let (a, b) = (new_id(), new_id());
        assert!(plain_id(&a) && plain_id(&b));
        assert!(!plain_id("../x") && !plain_id("a b") && !plain_id(""));
    }
}
