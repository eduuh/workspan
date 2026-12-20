use super::{native_job_line, Config};
use bn_core::{cmds, skills};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::env;
use std::process::Command;
use std::time::Duration;

type Capture<'a> = dyn Fn(Command, Duration) -> Option<String> + 'a;

pub(super) struct Client<'a> {
    pub(super) cfg: &'a Config,
    pub(super) timeout: Duration,
    pub(super) capture: &'a Capture<'a>,
}

fn timeout(key: &str, default: u32) -> Duration {
    let seconds = env::var(key)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default);
    Duration::from_secs(u64::from(seconds))
}

fn capture(command: Command, timeout: Duration) -> Option<String> {
    // Credentials, calendar contents and email text do not belong in the argv action log.
    let result = cmds::run_captured(command, timeout).ok()?;
    (result.code == Some(0) && !result.timed_out && !result.stdout.trim().is_empty())
        .then_some(result.stdout)
}

fn tool_path() -> std::ffi::OsString {
    if cfg!(windows) {
        env::var_os("PATH").unwrap_or_default()
    } else {
        cmds::job_path().into()
    }
}

fn tool(name: &str) -> Command {
    let mut command = Command::new(name);
    command.env("PATH", tool_path());
    command
}

impl<'a> Client<'a> {
    pub(super) fn new(cfg: &'a Config, timeout_key: &str) -> Option<Self> {
        let name = format!("workiq{}", env::consts::EXE_SUFFIX);
        let installed = env::split_paths(&tool_path())
            .any(|dir| crate::cmd::dispatch::is_executable(&dir.join(&name)));
        installed.then(|| Self {
            cfg,
            timeout: timeout(timeout_key, 150),
            capture: &capture,
        })
    }

    pub(super) fn ask<T: DeserializeOwned>(
        &self,
        source: &str,
        args: &[(&str, &str)],
    ) -> Result<Option<Vec<T>>, String> {
        let base = env::current_dir().map_err(|e| e.to_string())?;
        let values: Map<String, Value> = args
            .iter()
            .map(|(k, v)| (k.to_string(), Value::from(*v)))
            .collect();
        let prompt = |kind: &str, args| {
            let name = format!("{source}-{kind}");
            skills::render_required(self.cfg, &base, &name, args)
                .map_err(|_| format!("could not render {name}"))
        };
        let question = prompt("query", Some(&values))?;
        let schema = prompt("schema", None)?;
        let mut workiq = tool("workiq");
        workiq.args(["ask", "-q", &question]);
        let Some(answer) = (self.capture)(workiq, self.timeout) else {
            native_job_line(
                &format!("{source}: no WorkIQ answer; retaining existing data"),
                false,
            );
            return Ok(None);
        };
        let rules = if env::var("BN_PROMPT_AI").as_deref() == Ok("0") {
            None
        } else {
            let args = Map::from_iter([("schema".into(), Value::String(schema))]);
            skills::render_required(self.cfg, &base, "m365-normalize", Some(&args)).ok()
        };
        let rows = self.normalize(rules.as_deref(), &answer);
        if rows.is_none() {
            native_job_line(
                &format!("{source}: invalid WorkIQ answer; retaining existing data"),
                false,
            );
        }
        Ok(rows)
    }

    fn normalize<T: DeserializeOwned>(&self, rules: Option<&str>, answer: &str) -> Option<Vec<T>> {
        if let Some(rules) = rules {
            let model = env::var("BN_PROMPT_MODEL")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "auto".into());
            let input = &answer[..answer.floor_char_boundary(16_000)];
            let prompt = format!("{rules}\n\n--- INPUT ---\n{input}\n--- END INPUT ---");
            let mut copilot = tool("copilot");
            copilot.args(["-p", &prompt, "--model", &model, "--no-color"]);
            if let Some(text) = (self.capture)(copilot, timeout("BN_PROMPT_TIMEOUT", 60)) {
                let text = text.trim();
                let body = text
                    .strip_prefix("```json")
                    .or_else(|| text.strip_prefix("```"))
                    .unwrap_or(text);
                if let Ok(rows) =
                    serde_json::from_str(body.strip_suffix("```").unwrap_or(body).trim())
                {
                    return Some(rows);
                }
            }
        }
        serde_json::from_str(answer).ok()
    }
}
