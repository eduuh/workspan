use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFingerprint {
    pub version: u32,
    pub policy: String,
    pub head: String,
    pub digest: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkspaceObservation {
    Complete { fingerprint: WorkspaceFingerprint },
    Incomplete { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBinding {
    pub before: WorkspaceObservation,
    pub after: WorkspaceObservation,
}

impl WorkspaceBinding {
    pub fn stable(&self) -> Option<&WorkspaceFingerprint> {
        match (&self.before, &self.after) {
            (
                WorkspaceObservation::Complete {
                    fingerprint: before,
                },
                WorkspaceObservation::Complete { fingerprint: after },
            ) if before.version == 1 && before == after => Some(before),
            _ => None,
        }
    }
}
