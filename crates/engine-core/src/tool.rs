//! The `Tool` trait: one capability the agent can use.
//!
//! To add a feature to an agent you write a struct, implement `Tool` for it,
//! and register it. The agent loop never changes.

use std::{fmt, path::PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{brain::ToolSpec, error::ToolError, text::truncate_chars};

/// How much harm a tool call could do. Ordered: `Safe < Moderate < Dangerous`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    /// Only reads or shows things (search, read a file, open an app).
    Safe,
    /// Changes things but can be undone (move a file, cancel a reminder).
    Moderate,
    /// Can't be undone (delete, send, pay, shut down).
    Dangerous,
}

impl fmt::Display for RiskLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RiskLevel::Safe => "safe",
            RiskLevel::Moderate => "moderate",
            RiskLevel::Dangerous => "dangerous",
        })
    }
}

/// Shared information every tool can use while running.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Where the agent keeps its own files (notes, logs...).
    pub data_dir: PathBuf,
}

/// One capability the agent can use.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Unique name the model uses to call it, in `snake_case`.
    fn name(&self) -> &str;

    /// One or two sentences telling the model *when* to use this tool.
    /// Small local models rely heavily on this, so be specific.
    fn description(&self) -> &str;

    /// JSON Schema of the arguments, e.g.
    /// `{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}`.
    fn parameters(&self) -> Value;

    /// Risk of this particular call. It gets the arguments, so one tool can be
    /// safe for some calls and dangerous for others.
    fn risk(&self, args: &Value) -> RiskLevel;

    /// A short human-readable summary, shown in the UI and when asking for
    /// confirmation. Override it to make confirmations easy to read.
    fn describe_call(&self, args: &Value) -> String {
        format!("{} {}", self.name(), truncate_chars(&args.to_string(), 120))
    }

    /// Do the work. Return text for the model to read.
    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<String, ToolError>;

    /// The description sent to the model. You normally don't override this.
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().to_string(),
            description: self.description().to_string(),
            parameters: self.parameters(),
        }
    }
}

/// Turn the model's JSON arguments into a typed struct.
///
/// ```ignore
/// #[derive(Deserialize)]
/// struct Args { path: String }
/// let args: Args = parse_args(args)?;
/// ```
///
/// On failure the error explains what was wrong, which the model reads and
/// usually fixes on its next try.
pub fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|err| ToolError::InvalidArgs(err.to_string()))
}

/// Clean up arguments from models that don't follow the spec exactly.
///
/// - `null` or missing → `{}`
/// - a JSON object encoded as a string (`"{\"path\":\"x\"}"`) → that object
/// - anything else is returned unchanged
pub fn normalize_args(raw: Value) -> Value {
    match raw {
        Value::Null => json!({}),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return json!({});
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(parsed) => parsed,
                Err(_) => Value::String(text),
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_levels_are_ordered() {
        assert!(RiskLevel::Safe < RiskLevel::Moderate);
        assert!(RiskLevel::Moderate < RiskLevel::Dangerous);
    }

    #[test]
    fn normalize_handles_common_model_mistakes() {
        assert_eq!(normalize_args(Value::Null), json!({}));
        assert_eq!(normalize_args(json!("")), json!({}));
        assert_eq!(normalize_args(json!("{\"a\":1}")), json!({"a": 1}));
        assert_eq!(normalize_args(json!({"a": 1})), json!({"a": 1}));
        assert_eq!(normalize_args(json!("not json")), json!("not json"));
    }

    #[test]
    fn parse_args_reports_missing_fields() {
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct Args {
            path: String,
        }
        let err = parse_args::<Args>(json!({})).unwrap_err();
        assert!(err.to_string().contains("path"));
    }
}
