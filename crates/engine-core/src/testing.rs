//! Helpers for testing agents and tools without a real model.
//!
//! `ScriptedBrain` replays replies you write in advance, so the agent loop
//! can be tested quickly and deterministically, with no Ollama running.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{
    brain::{Brain, ChatRequest, ChatResponse},
    error::{BrainError, ToolError},
    event::{AgentEvent, EventSink},
    message::{Message, ToolCall},
    tool::{RiskLevel, Tool, ToolContext},
};

#[derive(Default)]
struct ScriptState {
    replies: VecDeque<Message>,
    requests: Vec<Vec<Message>>,
    output_schemas: Vec<Option<Value>>,
}

/// A fake brain that returns pre-written replies in order and records every
/// request it received. Cloning shares the same script, so a test can keep a
/// clone to inspect after handing the original to the agent.
#[derive(Clone, Default)]
pub struct ScriptedBrain {
    state: Arc<Mutex<ScriptState>>,
}

impl ScriptedBrain {
    pub fn new(replies: Vec<Message>) -> Self {
        Self {
            state: Arc::new(Mutex::new(ScriptState {
                replies: replies.into(),
                ..ScriptState::default()
            })),
        }
    }

    /// Every conversation the agent sent, in order.
    pub fn requests(&self) -> Vec<Vec<Message>> {
        self.state.lock().unwrap().requests.clone()
    }

    /// The output schema of every request, in order (`None` = plain text).
    pub fn output_schemas(&self) -> Vec<Option<Value>> {
        self.state.lock().unwrap().output_schemas.clone()
    }
}

#[async_trait]
impl Brain for ScriptedBrain {
    fn name(&self) -> String {
        "scripted".to_string()
    }

    async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResponse, BrainError> {
        let mut state = self.state.lock().unwrap();
        state.requests.push(request.messages.to_vec());
        state.output_schemas.push(request.output_schema.cloned());
        match state.replies.pop_front() {
            Some(message) => Ok(ChatResponse {
                message,
                usage: None,
            }),
            None => Err(BrainError::InvalidResponse(
                "the scripted brain ran out of replies".to_string(),
            )),
        }
    }
}

/// Build a tool call with an empty id (the agent fills ids in).
pub fn tool_call(name: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: String::new(),
        name: name.to_string(),
        arguments,
    }
}

/// A safe tool that returns its `text` argument.
pub struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Returns the given text unchanged."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "text": { "type": "string" } },
            "required": ["text"]
        })
    }

    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        Ok(args["text"].as_str().unwrap_or_default().to_string())
    }
}

/// An event sink that stores events so tests can check them.
#[derive(Clone, Default)]
pub struct RecordingSink {
    events: Arc<Mutex<Vec<AgentEvent>>>,
}

impl RecordingSink {
    pub fn events(&self) -> Vec<AgentEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: AgentEvent) {
        self.events.lock().unwrap().push(event);
    }
}
