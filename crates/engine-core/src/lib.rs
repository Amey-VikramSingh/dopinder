//! # engine-core
//!
//! The heart of the engine. It has no idea it is "Dopinder": any agent is
//! built from these pieces plus a config.
//!
//! How the pieces fit:
//!
//! ```text
//!   user input ──▶ Agent::run_turn
//!                     │
//!                     ├─▶ Brain::chat        (the LLM decides: answer, or call tools)
//!                     ├─▶ SafetyPolicy       (does this call need the user's OK?)
//!                     ├─▶ Confirmer          (ask the user)
//!                     ├─▶ Tool::run          (do the actual work)
//!                     ├─▶ AuditLog           (record what happened)
//!                     └─▶ EventSink          (tell the UI what is going on)
//! ```
//!
//! - [`Brain`] is any language model. `engine-brain` implements it for Ollama
//!   and Claude.
//! - [`Tool`] is one capability (open an app, search the web...). Tools live in
//!   their own crates and are added to a [`ToolRegistry`].
//! - [`Agent`] runs the loop: think → call tools → read results → repeat.

pub mod agent;
pub mod brain;
pub mod error;
pub mod event;
pub mod message;
pub mod registry;
pub mod safety;
pub mod structured;
pub mod testing;
pub mod text;
pub mod tool;

pub use agent::{Agent, AgentBuilder, AgentConfig};
pub use brain::{Brain, ChatRequest, ChatResponse, ToolSpec, Usage, UsageTotals};
pub use error::{AgentError, BrainError, ToolError};
pub use event::{AgentEvent, EventSink, NoopEventSink};
pub use message::{Message, ProviderContent, Role, ToolCall};
pub use registry::ToolRegistry;
pub use safety::{
    AlwaysApprove, AlwaysDeny, AuditLog, AuditOutcome, ConfirmRequest, Confirmer, SafetyPolicy,
};
pub use structured::{StructuredReply, ask_structured};
pub use tool::{RiskLevel, Tool, ToolContext, normalize_args, parse_args};

/// Version of the engine, taken from Cargo.toml at compile time.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
