//! The agent loop.
//!
//! One "turn" is one thing the user says. Inside a turn the agent may take
//! several "steps": each step asks the brain what to do next, and if the brain
//! wants tools, runs them and feeds the results back. The turn ends when the
//! brain replies with plain text (the answer) or the step limit is reached.
//!
//! ```text
//! user: "find my resume and open it"
//!   step 1  brain → find_files {query:"resume"}     tool → "1. D:\...\Resume.pdf"
//!   step 2  brain → open_file {path:"D:\...\Resume.pdf"}  tool → "Opened"
//!   step 3  brain → "Opened your resume (Resume.pdf)."   ← final answer
//! ```

use std::{path::PathBuf, sync::Arc, time::Duration};

use chrono::Local;
use tracing::{debug, info, warn};

use crate::{
    brain::{Brain, ChatRequest, ToolSpec, UsageTotals},
    error::{AgentError, ToolError},
    event::{AgentEvent, EventSink, NoopEventSink},
    message::{Message, Role, ToolCall},
    registry::ToolRegistry,
    safety::{AlwaysDeny, AuditLog, AuditOutcome, ConfirmRequest, Confirmer, SafetyPolicy},
    text::truncate_chars,
    tool::{ToolContext, normalize_args},
};

/// Settings for one agent. Dopinder fills this from its TOML config; another
/// agent would fill it differently, with the same engine underneath.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Display name, e.g. "Dopinder".
    pub name: String,
    /// Persona and rules, sent as the system message.
    pub system_prompt: String,
    /// Maximum brain calls per turn. Stops runaway tool loops.
    pub max_steps: usize,
    /// Messages kept in memory between turns (older ones are dropped).
    pub max_history_messages: usize,
    /// How long a single tool may run.
    pub tool_timeout: Duration,
    /// Tool output longer than this is cut before the model sees it.
    pub max_tool_output_chars: usize,
    pub safety: SafetyPolicy,
    /// Where the agent keeps its files.
    pub data_dir: PathBuf,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            name: "Agent".to_string(),
            system_prompt: "You are a helpful assistant.".to_string(),
            max_steps: 8,
            max_history_messages: 40,
            tool_timeout: Duration::from_secs(60),
            max_tool_output_chars: 12_000,
            safety: SafetyPolicy::default(),
            data_dir: PathBuf::from("."),
        }
    }
}

/// Builds an [`Agent`]. Only the config and the brain are required; the rest
/// have safe defaults (no tools, deny every confirmation, no audit file).
pub struct AgentBuilder {
    config: AgentConfig,
    brain: Box<dyn Brain>,
    tools: ToolRegistry,
    confirmer: Arc<dyn Confirmer>,
    events: Arc<dyn EventSink>,
    audit: AuditLog,
}

impl AgentBuilder {
    pub fn tools(mut self, tools: ToolRegistry) -> Self {
        self.tools = tools;
        self
    }

    pub fn confirmer(mut self, confirmer: impl Confirmer + 'static) -> Self {
        self.confirmer = Arc::new(confirmer);
        self
    }

    pub fn events(mut self, events: impl EventSink + 'static) -> Self {
        self.events = Arc::new(events);
        self
    }

    pub fn audit(mut self, audit: AuditLog) -> Self {
        self.audit = audit;
        self
    }

    pub fn build(self) -> Agent {
        let tool_specs = self.tools.specs();
        let ctx = ToolContext {
            data_dir: self.config.data_dir.clone(),
        };
        Agent {
            config: self.config,
            brain: self.brain,
            tools: self.tools,
            tool_specs,
            confirmer: self.confirmer,
            events: self.events,
            audit: self.audit,
            ctx,
            history: Vec::new(),
            last_turn_usage: UsageTotals::default(),
            session_usage: UsageTotals::default(),
        }
    }
}

/// A running agent: a brain, tools, safety rules and a conversation.
pub struct Agent {
    config: AgentConfig,
    brain: Box<dyn Brain>,
    tools: ToolRegistry,
    tool_specs: Vec<ToolSpec>,
    confirmer: Arc<dyn Confirmer>,
    events: Arc<dyn EventSink>,
    audit: AuditLog,
    ctx: ToolContext,
    /// The conversation so far, without the system message (that one is
    /// rebuilt on every step so it always has the current time).
    history: Vec<Message>,
    /// Tokens and cost of the most recent turn.
    last_turn_usage: UsageTotals,
    /// Tokens and cost since the agent started.
    session_usage: UsageTotals,
}

impl Agent {
    pub fn builder(config: AgentConfig, brain: Box<dyn Brain>) -> AgentBuilder {
        AgentBuilder {
            config,
            brain,
            tools: ToolRegistry::new(),
            confirmer: Arc::new(AlwaysDeny),
            events: Arc::new(NoopEventSink),
            audit: AuditLog::disabled(),
        }
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    pub fn brain_name(&self) -> String {
        self.brain.name()
    }

    /// What the most recent turn used (all its brain calls together).
    pub fn last_turn_usage(&self) -> &UsageTotals {
        &self.last_turn_usage
    }

    /// What this agent has used since it started.
    pub fn session_usage(&self) -> &UsageTotals {
        &self.session_usage
    }

    /// Swap the model at runtime (e.g. `/brain claude`).
    pub fn set_brain(&mut self, brain: Box<dyn Brain>) {
        info!(from = %self.brain.name(), to = %brain.name(), "switching brain");
        self.brain = brain;
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// Add an exchange that happened outside `run_turn`, e.g. a scheduled
    /// message the agent sent first. Added as a user/assistant pair so the
    /// history keeps alternating the way every provider expects.
    pub fn add_exchange(&mut self, user: &str, assistant: &str) {
        self.history.push(Message::user(user));
        self.history.push(Message::assistant(assistant));
    }

    /// Handle one thing the user said and return the agent's answer.
    pub async fn run_turn(&mut self, input: &str) -> Result<String, AgentError> {
        let turn_start = self.history.len();
        self.history.push(Message::user(stamp_with_time(input)));
        self.last_turn_usage = UsageTotals::default();
        info!(agent = %self.config.name, "turn started");

        for step in 1..=self.config.max_steps {
            self.events.emit(AgentEvent::StepStarted { step });

            let messages = self.build_messages();
            let request = ChatRequest {
                messages: &messages,
                tools: &self.tool_specs,
                output_schema: None,
            };
            let response = match self.brain.chat(request).await {
                Ok(response) => response,
                Err(err) => {
                    // Undo this turn so the history stays clean for a retry.
                    warn!(error = %err, step, "brain call failed; rolling back the turn");
                    self.history.truncate(turn_start);
                    return Err(err.into());
                }
            };
            // Count every call that got an answer, even if the turn later
            // fails: the provider has billed it either way.
            self.last_turn_usage.add(response.usage.as_ref());
            self.session_usage.add(response.usage.as_ref());
            if let Some(usage) = response.usage {
                debug!(
                    step,
                    input_tokens = usage.input_tokens,
                    output_tokens = usage.output_tokens,
                    cache_read_tokens = usage.cache_read_tokens,
                    cache_write_tokens = usage.cache_write_tokens,
                    cost_usd = usage.cost_usd,
                    "brain usage"
                );
            }

            let mut reply = response.message;
            reply.role = Role::Assistant;
            for (index, call) in reply.tool_calls.iter_mut().enumerate() {
                if call.id.is_empty() {
                    call.id = format!("call_{turn_start}_{step}_{index}");
                }
            }
            let calls = reply.tool_calls.clone();
            let content = reply.content.clone();
            self.history.push(reply);

            // No tool calls means the model has given its final answer.
            if calls.is_empty() {
                self.trim_history();
                return Ok(content);
            }

            for call in &calls {
                let output = self.execute_tool_call(call).await;
                self.history.push(Message::tool_result(call, output));
            }
        }

        // Out of steps. Leave a note in the history so the model knows next turn.
        self.history.push(Message::assistant(format!(
            "(I stopped after {} steps without finishing this request.)",
            self.config.max_steps
        )));
        self.trim_history();
        Err(AgentError::MaxStepsReached(self.config.max_steps))
    }

    /// System message followed by the history.
    ///
    /// The system message never changes, on purpose: providers reuse work
    /// for a prompt that starts the same way as the last one (Claude's prompt
    /// cache, Ollama's loaded context). So the current time lives in each
    /// user message (see [`stamp_with_time`]), not up here.
    fn build_messages(&self) -> Vec<Message> {
        let system = format!(
            "{}\n\nEach user message starts with the local date and time it was sent, \
             in square brackets. Treat the newest one as the current time.",
            self.config.system_prompt
        );
        let mut messages = Vec::with_capacity(self.history.len() + 1);
        messages.push(Message::system(system));
        messages.extend(self.history.iter().cloned());
        messages
    }

    /// Run one tool call through the safety checks. Always returns text for
    /// the model: errors are explained rather than thrown, so the model can
    /// recover (fix its arguments, try another tool, or tell the user).
    async fn execute_tool_call(&self, call: &ToolCall) -> String {
        let Some(tool) = self.tools.get(&call.name) else {
            warn!(tool = %call.name, "model asked for an unknown tool");
            self.events.emit(AgentEvent::UnknownTool {
                name: call.name.clone(),
            });
            self.audit.record(
                &call.name,
                None,
                AuditOutcome::UnknownTool,
                &call.arguments,
                "",
            );
            let available: Vec<&str> = self.tools.names().collect();
            return format!(
                "Error: there is no tool called '{}'. Available tools: {}.",
                call.name,
                available.join(", ")
            );
        };

        let args = normalize_args(call.arguments.clone());
        if !args.is_object() {
            return format!(
                "Error: the arguments for '{}' must be a JSON object, but got: {}",
                call.name,
                truncate_chars(&args.to_string(), 200)
            );
        }

        let risk = tool.risk(&args);
        let summary = tool.describe_call(&args);

        if self.config.safety.needs_confirmation(risk) {
            let request = ConfirmRequest {
                tool: call.name.clone(),
                risk,
                summary: summary.clone(),
                arguments: args.clone(),
            };
            if !self.confirmer.confirm(&request).await {
                info!(tool = %call.name, "user denied tool call");
                self.events.emit(AgentEvent::ToolCallDenied {
                    name: call.name.clone(),
                    summary,
                });
                self.audit
                    .record(&call.name, Some(risk), AuditOutcome::Denied, &args, "");
                return "The user declined this action, so it was not performed. \
                        Do not try it again; ask the user what they would like instead."
                    .to_string();
            }
        }

        self.events.emit(AgentEvent::ToolCallStarted {
            name: call.name.clone(),
            summary,
        });
        debug!(tool = %call.name, args = %args, "running tool");

        let timeout = self.config.tool_timeout;
        let result = tokio::time::timeout(timeout, tool.run(args.clone(), &self.ctx)).await;
        let (outcome, text) = match result {
            Ok(Ok(output)) => (AuditOutcome::Success, output),
            Ok(Err(err)) => (AuditOutcome::Failed, format!("Error: {err}")),
            Err(_elapsed) => (
                AuditOutcome::Failed,
                format!("Error: {}", ToolError::Timeout(timeout.as_secs())),
            ),
        };

        let max = self.config.max_tool_output_chars;
        let text = if text.chars().count() > max {
            format!(
                "{}\n[output cut to the first {max} characters]",
                truncate_chars(&text, max)
            )
        } else {
            text
        };

        debug!(tool = %call.name, ?outcome, "tool finished");
        self.events.emit(AgentEvent::ToolCallFinished {
            name: call.name.clone(),
            success: outcome == AuditOutcome::Success,
            preview: truncate_chars(&text, 160),
        });
        self.audit
            .record(&call.name, Some(risk), outcome, &args, &text);
        text
    }

    /// Drop the oldest messages once the history is too long. It only cuts at
    /// the start of a turn (a user message), so a tool call is never separated
    /// from its result.
    fn trim_history(&mut self) {
        let max = self.config.max_history_messages.max(2);
        if self.history.len() <= max {
            return;
        }
        let mut cut = self.history.len() - max;
        while cut < self.history.len() && self.history[cut].role != Role::User {
            cut += 1;
        }
        if cut >= self.history.len() {
            // The latest turn alone is longer than the limit: keep that turn.
            cut = self
                .history
                .iter()
                .rposition(|message| message.role == Role::User)
                .unwrap_or(0);
        }
        self.history.drain(..cut);
    }
}

/// `"[Wednesday, 25 November 2026, 18:39 (UTC+05:30)]\nwhat's the time?"`
///
/// Stamped once, when the user speaks, and never changed afterwards, so the
/// conversation stays byte-for-byte the same from one step to the next.
fn stamp_with_time(input: &str) -> String {
    let now = Local::now().format("%A, %d %B %Y, %H:%M (UTC%:z)");
    format!("[{now}]\n{input}")
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use async_trait::async_trait;
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        safety::AlwaysApprove,
        testing::{EchoTool, RecordingSink, ScriptedBrain, tool_call},
        tool::{RiskLevel, Tool},
    };

    /// A dangerous tool that records whether it ran.
    struct DeleteEverything {
        ran: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Tool for DeleteEverything {
        fn name(&self) -> &str {
            "delete_everything"
        }
        fn description(&self) -> &str {
            "Deletes everything."
        }
        fn parameters(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }
        fn risk(&self, _args: &Value) -> RiskLevel {
            RiskLevel::Dangerous
        }
        async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
            self.ran.store(true, Ordering::SeqCst);
            Ok("deleted".into())
        }
    }

    fn echo_registry() -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        tools.register(EchoTool);
        tools
    }

    #[tokio::test]
    async fn answers_directly_when_no_tool_is_needed() {
        let brain = ScriptedBrain::new(vec![Message::assistant("Hello!")]);
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain)).build();

        let answer = agent.run_turn("hi").await.unwrap();

        assert_eq!(answer, "Hello!");
        assert_eq!(agent.history().len(), 2);
    }

    #[tokio::test]
    async fn runs_a_tool_and_feeds_the_result_back() {
        let brain = ScriptedBrain::new(vec![
            Message::assistant_with_tools("", vec![tool_call("echo", json!({"text": "ping"}))]),
            Message::assistant("The tool said ping."),
        ]);
        let probe = brain.clone();
        let sink = RecordingSink::default();
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain))
            .tools(echo_registry())
            .events(sink.clone())
            .build();

        let answer = agent.run_turn("echo ping").await.unwrap();

        assert_eq!(answer, "The tool said ping.");
        // The second brain call must include the tool's result.
        let second_request = &probe.requests()[1];
        let tool_message = second_request.last().unwrap();
        assert_eq!(tool_message.role, Role::Tool);
        assert_eq!(tool_message.content, "ping");
        assert_eq!(tool_message.tool_name.as_deref(), Some("echo"));
        assert!(
            sink.events()
                .iter()
                .any(|event| matches!(event, AgentEvent::ToolCallFinished { success: true, .. }))
        );
    }

    #[tokio::test]
    async fn prompt_start_stays_the_same_across_steps() {
        let brain = ScriptedBrain::new(vec![
            Message::assistant_with_tools("", vec![tool_call("echo", json!({"text": "a"}))]),
            Message::assistant("done"),
        ]);
        let probe = brain.clone();
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain))
            .tools(echo_registry())
            .build();

        agent.run_turn("echo a").await.unwrap();

        let requests = probe.requests();
        let (first, second) = (&requests[0], &requests[1]);
        // Step 2 must begin with exactly what step 1 sent, so caches can reuse it.
        assert_eq!(&second[..first.len()], &first[..]);
        // The time is on the user's message, not in the system prompt.
        let user = &first[1];
        assert_eq!(user.role, Role::User);
        assert!(user.content.starts_with('['));
        assert!(user.content.ends_with("]\necho a"));
    }

    #[tokio::test]
    async fn unknown_tool_is_reported_to_the_model() {
        let brain = ScriptedBrain::new(vec![
            Message::assistant_with_tools("", vec![tool_call("fly_to_moon", json!({}))]),
            Message::assistant("Sorry, I can't do that."),
        ]);
        let probe = brain.clone();
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain))
            .tools(echo_registry())
            .build();

        agent.run_turn("fly me to the moon").await.unwrap();

        let tool_message = probe.requests()[1].last().unwrap().clone();
        assert!(
            tool_message
                .content
                .contains("no tool called 'fly_to_moon'")
        );
        assert!(tool_message.content.contains("echo"));
    }

    #[tokio::test]
    async fn denied_tools_do_not_run() {
        let ran = Arc::new(AtomicBool::new(false));
        let mut tools = ToolRegistry::new();
        tools.register(DeleteEverything { ran: ran.clone() });
        let brain = ScriptedBrain::new(vec![
            Message::assistant_with_tools("", vec![tool_call("delete_everything", json!({}))]),
            Message::assistant("Okay, I won't."),
        ]);
        // The default confirmer denies everything.
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain))
            .tools(tools)
            .build();

        agent.run_turn("delete everything").await.unwrap();

        assert!(!ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn approved_tools_run() {
        let ran = Arc::new(AtomicBool::new(false));
        let mut tools = ToolRegistry::new();
        tools.register(DeleteEverything { ran: ran.clone() });
        let brain = ScriptedBrain::new(vec![
            Message::assistant_with_tools("", vec![tool_call("delete_everything", json!({}))]),
            Message::assistant("Done."),
        ]);
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain))
            .tools(tools)
            .confirmer(AlwaysApprove)
            .build();

        agent.run_turn("delete everything").await.unwrap();

        assert!(ran.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn stops_after_max_steps() {
        let looping_call =
            || Message::assistant_with_tools("", vec![tool_call("echo", json!({"text": "again"}))]);
        let brain = ScriptedBrain::new(vec![looping_call(), looping_call(), looping_call()]);
        let config = AgentConfig {
            max_steps: 2,
            ..AgentConfig::default()
        };
        let mut agent = Agent::builder(config, Box::new(brain))
            .tools(echo_registry())
            .build();

        let err = agent.run_turn("loop forever").await.unwrap_err();

        assert!(matches!(err, AgentError::MaxStepsReached(2)));
    }

    #[tokio::test]
    async fn brain_failure_rolls_back_the_turn() {
        // An empty script makes the brain fail on its first call.
        let brain = ScriptedBrain::new(vec![]);
        let mut agent = Agent::builder(AgentConfig::default(), Box::new(brain)).build();

        assert!(agent.run_turn("hello?").await.is_err());
        assert!(agent.history().is_empty());
    }

    #[tokio::test]
    async fn history_is_trimmed_at_turn_boundaries() {
        let replies = (0..5)
            .map(|i| Message::assistant(format!("answer {i}")))
            .collect();
        let brain = ScriptedBrain::new(replies);
        let config = AgentConfig {
            max_history_messages: 4,
            ..AgentConfig::default()
        };
        let mut agent = Agent::builder(config, Box::new(brain)).build();

        for i in 0..5 {
            agent.run_turn(&format!("question {i}")).await.unwrap();
        }

        let history = agent.history();
        assert!(history.len() <= 4);
        assert_eq!(history[0].role, Role::User);
        assert_eq!(history.last().unwrap().content, "answer 4");
    }
}
