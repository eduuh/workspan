use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationIdentity {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
}

impl VerificationIdentity {
    pub fn new() -> Result<Self, String> {
        use ring::rand::SecureRandom;
        let mut bytes = [0; 16];
        ring::rand::SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| "cannot generate verification identity".to_string())?;
        Ok(Self {
            run_id: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            ..Self::default()
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalOutcome {
    Passed,
    Failed,
    TimedOut,
    Cancelled,
    SpawnFailed,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationOutcome {
    pub version: u32,
    pub identity: VerificationIdentity,
    pub started_at: String,
    pub finished_at: String,
    pub elapsed_ms: u64,
    pub terminal: TerminalOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    #[serde(default)]
    pub cleanup_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_ref: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<super::fingerprint::WorkspaceBinding>,
}

impl VerificationOutcome {
    pub fn successful(&self) -> bool {
        self.version == 1
            && !self.identity.run_id.is_empty()
            && self.terminal == TerminalOutcome::Passed
            && self.exit_code == Some(0)
            && self.signal.is_none()
            && self.cleanup_complete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_status_and_cleanup_override_zero_exit() {
        let mut run = VerificationOutcome {
            version: 1,
            identity: VerificationIdentity::new().unwrap(),
            terminal: TerminalOutcome::Passed,
            exit_code: Some(0),
            cleanup_complete: true,
            ..VerificationOutcome::default()
        };
        assert!(run.successful());
        for terminal in [
            TerminalOutcome::TimedOut,
            TerminalOutcome::Cancelled,
            TerminalOutcome::SpawnFailed,
            TerminalOutcome::Failed,
        ] {
            run.terminal = terminal;
            assert!(!run.successful());
        }
        run.terminal = TerminalOutcome::Passed;
        run.cleanup_complete = false;
        assert!(!run.successful());
        run.cleanup_complete = true;
        run.version = 2;
        assert!(!run.successful());
        let mut value = serde_json::to_value(&run).unwrap();
        value["terminal"] = "future_status".into();
        let unknown: VerificationOutcome = serde_json::from_value(value).unwrap();
        assert!(!unknown.successful());
    }
}
