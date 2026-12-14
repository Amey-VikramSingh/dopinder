//! System information tools.

use async_trait::async_trait;
use chrono::Local;
use engine_core::{RiskLevel, Tool, ToolContext, ToolError};
use serde_json::{Value, json};

/// `system_time`: the current date and time.
///
/// The system prompt already contains the time, but small models often
/// still prefer to "look it up", so a tool makes them more reliable.
pub struct SystemTimeTool;

#[async_trait]
impl Tool for SystemTimeTool {
    fn name(&self) -> &str {
        "system_time"
    }

    fn description(&self) -> &str {
        "Get the current local date, time, day of the week and time zone."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        Ok(Local::now()
            .format("%A, %d %B %Y, %H:%M:%S (UTC%:z)")
            .to_string())
    }
}
