//! Events let a UI show what the agent is doing, without the engine knowing
//! anything about the UI (CLI today, voice and GUI later).

/// Something that happened during a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// The agent is asking the model what to do next.
    StepStarted { step: usize },
    /// A tool is about to run.
    ToolCallStarted { name: String, summary: String },
    /// A tool finished. `preview` is the start of its output.
    ToolCallFinished {
        name: String,
        success: bool,
        preview: String,
    },
    /// The user said no to a tool call.
    ToolCallDenied { name: String, summary: String },
    /// The model asked for a tool that doesn't exist.
    UnknownTool { name: String },
}

/// Receives events. Implement this in each interface.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: AgentEvent);
}

/// Ignores all events.
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn emit(&self, _event: AgentEvent) {}
}
