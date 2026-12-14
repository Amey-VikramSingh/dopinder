//! Safety: deciding which actions need the user's OK, asking for it, and
//! keeping a record of everything the agent did.

use std::{fs::OpenOptions, io::Write, path::PathBuf, sync::Mutex};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::{text::truncate_chars, tool::RiskLevel};

/// Which actions need confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SafetyPolicy {
    /// Calls at this risk level or higher must be confirmed by the user.
    pub confirm_at: RiskLevel,
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            confirm_at: RiskLevel::Moderate,
        }
    }
}

impl SafetyPolicy {
    pub fn needs_confirmation(&self, risk: RiskLevel) -> bool {
        risk >= self.confirm_at
    }
}

/// What the agent wants permission for.
#[derive(Debug, Clone)]
pub struct ConfirmRequest {
    pub tool: String,
    pub risk: RiskLevel,
    /// Human-readable summary from [`crate::Tool::describe_call`].
    pub summary: String,
    pub arguments: Value,
}

/// Asks the user to approve an action. The CLI asks y/n; a GUI could show a
/// dialog; a phone app could send a notification. The engine doesn't care.
#[async_trait]
pub trait Confirmer: Send + Sync {
    async fn confirm(&self, request: &ConfirmRequest) -> bool;
}

/// Approves everything. Only for tests and trusted automation.
pub struct AlwaysApprove;

#[async_trait]
impl Confirmer for AlwaysApprove {
    async fn confirm(&self, _request: &ConfirmRequest) -> bool {
        true
    }
}

/// Denies everything. The default, so a misconfigured agent fails safe.
pub struct AlwaysDeny;

#[async_trait]
impl Confirmer for AlwaysDeny {
    async fn confirm(&self, _request: &ConfirmRequest) -> bool {
        false
    }
}

/// How a tool call ended, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Success,
    Failed,
    Denied,
    UnknownTool,
}

#[derive(Serialize)]
struct AuditRecord<'a> {
    timestamp: String,
    tool: &'a str,
    risk: Option<RiskLevel>,
    outcome: AuditOutcome,
    arguments: &'a Value,
    detail: &'a str,
}

/// Append-only log of every tool call, one JSON object per line
/// (the "JSON Lines" format), so it's easy to read and to search later.
pub struct AuditLog {
    path: Option<PathBuf>,
    lock: Mutex<()>,
}

impl AuditLog {
    pub fn to_file(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            lock: Mutex::new(()),
        }
    }

    pub fn disabled() -> Self {
        Self {
            path: None,
            lock: Mutex::new(()),
        }
    }

    pub fn record(
        &self,
        tool: &str,
        risk: Option<RiskLevel>,
        outcome: AuditOutcome,
        arguments: &Value,
        detail: &str,
    ) {
        let Some(path) = &self.path else { return };

        let detail = truncate_chars(detail, 500);
        let record = AuditRecord {
            timestamp: chrono::Local::now().to_rfc3339(),
            tool,
            risk,
            outcome,
            arguments,
            detail: &detail,
        };
        let line = match serde_json::to_string(&record) {
            Ok(line) => line,
            Err(err) => {
                tracing::warn!(error = %err, "could not serialize audit record");
                return;
            }
        };

        // A poisoned lock only means another thread panicked mid-write;
        // the file is still usable, so carry on.
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let result = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(err) = result {
            tracing::warn!(error = %err, path = %path.display(), "could not write audit log");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_confirms_at_and_above_threshold() {
        let policy = SafetyPolicy {
            confirm_at: RiskLevel::Moderate,
        };
        assert!(!policy.needs_confirmation(RiskLevel::Safe));
        assert!(policy.needs_confirmation(RiskLevel::Moderate));
        assert!(policy.needs_confirmation(RiskLevel::Dangerous));
    }
}
