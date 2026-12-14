//! The conversation data model.
//!
//! These types are provider-neutral. Each brain (Ollama, Claude, OpenAI...)
//! converts them to its own wire format, so the rest of the engine never
//! cares which model is behind it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Instructions for the model (persona, rules, current time).
    System,
    /// The human.
    User,
    /// The model.
    Assistant,
    /// The result of running a tool, sent back to the model.
    Tool,
}

/// The model asking to run a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Unique id within the conversation, so a result can point at its call.
    pub id: String,
    /// Name of the tool, e.g. `"find_files"`.
    pub name: String,
    /// Arguments as JSON, e.g. `{"query": "resume", "extension": "pdf"}`.
    pub arguments: Value,
}

/// A provider's own copy of an assistant message, kept so it can be sent
/// back to that provider *exactly* as it arrived.
///
/// Why: newer Claude models return "thinking" blocks next to the text and
/// tool calls, and the API requires them to come back unchanged on the next
/// request. Our neutral `Message` has no place for them, so the brain stores
/// the raw blocks here. Other providers ignore this field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderContent {
    /// Which brain wrote it, e.g. `"anthropic"`. Only that brain reads it.
    pub provider: String,
    /// The raw content, in that provider's own JSON format.
    pub content: Value,
}

/// One message in the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Tools the assistant wants to run (only on assistant messages).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Which call this is the result of (only on tool messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Name of the tool that produced this result (only on tool messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// The provider's raw version of this message (only on assistant messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_content: Option<ProviderContent>,
}

impl Message {
    fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            provider_content: None,
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }

    pub fn assistant_with_tools(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        let mut message = Self::new(Role::Assistant, content);
        message.tool_calls = tool_calls;
        message
    }

    /// The output of a tool, linked to the call that asked for it.
    pub fn tool_result(call: &ToolCall, content: impl Into<String>) -> Self {
        let mut message = Self::new(Role::Tool, content);
        message.tool_call_id = Some(call.id.clone());
        message.tool_name = Some(call.name.clone());
        message
    }

    pub fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}
