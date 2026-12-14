//! Claude brain: talks to Anthropic's Messages API (`POST /v1/messages`).
//!
//! Anthropic has no official SDK for Rust, so this speaks plain HTTP, just
//! like the Ollama brain. Docs: https://platform.claude.com/docs/en/api/messages
//!
//! How Claude differs from Ollama, and where the code below handles it:
//! - The system prompt is a top-level field, not a message ([`to_wire_messages`]).
//! - Tool results are sent by the *user* as `tool_result` blocks, and all the
//!   results of one step must be in a single user message (also there).
//! - Replies can contain `thinking` blocks that must be sent back unchanged
//!   on the next request. We keep the raw reply in `Message::provider_content`
//!   and replay it as-is ([`assistant_blocks`]).
//! - Safety classifiers can decline a request (`stop_reason: "refusal"`).
//!   `fallbacks: "default"` asks the API to retry on another model before
//!   giving up ([`supports_fallbacks`]).
//! - The agent resends the whole conversation on every step, so we turn on
//!   prompt caching: repeated prompt tokens then cost a fraction of the price.
//! - Busy or flaky moments (HTTP 429, 5xx) are retried a couple of times.

use std::{fmt, time::Duration};

use async_trait::async_trait;
use engine_core::{
    Brain, BrainError, ChatRequest, ChatResponse, Message, ProviderContent, Role, ToolCall,
    ToolSpec, Usage, normalize_args, text::truncate_chars,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::debug;

use crate::{
    http::{DEFAULT_RETRIES, Failure, is_placeholder_key, send_with_retries},
    pricing::claude_price,
};

/// Tag stored in `ProviderContent` so we only replay our own raw blocks.
const PROVIDER: &str = "anthropic";
/// The API version this code is written against (the `anthropic-version` header).
const API_VERSION: &str = "2026-10-21";
/// Beta flag that enables `fallbacks: "default"`.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// Settings for the Claude brain.
#[derive(Clone)]
pub struct ClaudeConfig {
    /// API address. Default `https://api.anthropic.com`.
    pub base_url: String,
    /// Model id, e.g. `claude-opus-5-5`.
    pub model: String,
    /// The secret API key. Comes from an environment variable, never a file.
    pub api_key: String,
    /// Longest reply allowed, in tokens (thinking counts too).
    pub max_tokens: u32,
    /// How hard the model thinks: `low`, `medium`, `high`, `xhigh` or `max`.
    /// `None` uses the model's own default.
    pub effort: Option<String>,
    /// How long one request may take.
    pub request_timeout: Duration,
}

impl Default for ClaudeConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.anthropic.com".to_string(),
            model: "claude-opus-5-5".to_string(),
            api_key: String::new(),
            max_tokens: 16_000,
            effort: Some("medium".to_string()),
            request_timeout: Duration::from_secs(300),
        }
    }
}

// Written by hand instead of `#[derive(Debug)]` so the API key can never end
// up in a log file by accident.
impl fmt::Debug for ClaudeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeConfig")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &"<hidden>")
            .field("max_tokens", &self.max_tokens)
            .field("effort", &self.effort)
            .field("request_timeout", &self.request_timeout)
            .finish()
    }
}

/// A [`Brain`] backed by Claude.
pub struct ClaudeBrain {
    config: ClaudeConfig,
    client: reqwest::Client,
}

impl ClaudeBrain {
    pub fn new(config: ClaudeConfig) -> Result<Self, BrainError> {
        let key = config.api_key.trim();
        if key.is_empty() {
            return Err(BrainError::Setup(
                "no Anthropic API key was given".to_string(),
            ));
        }
        // Catch the placeholder from our own instructions being saved as the
        // key (it happens!), instead of failing later with a vague HTTP 401.
        if is_placeholder_key(key) {
            return Err(BrainError::Setup(
                "the saved API key is placeholder text, not a real key. Run setx again \
                 with your real key from platform.claude.com (it starts with sk-ant-)"
                    .to_string(),
            ));
        }
        let client = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|err| BrainError::Connection(err.to_string()))?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &ClaudeConfig {
        &self.config
    }

    /// Send the request, retrying a few times on errors that usually pass
    /// (rate limits, overloaded servers, dropped connections).
    async fn send(&self, body: &WireRequest<'_>) -> Result<String, BrainError> {
        let url = format!("{}/v1/messages", self.config.base_url.trim_end_matches('/'));
        let build = || {
            let request = self
                .client
                .post(&url)
                .header("x-api-key", &self.config.api_key)
                .header("anthropic-version", API_VERSION)
                .json(body);
            if body.fallbacks.is_some() {
                request.header("anthropic-beta", FALLBACK_BETA)
            } else {
                request
            }
        };
        send_with_retries("Claude", DEFAULT_RETRIES, build)
            .await
            .map_err(|failure| match failure {
                Failure::Status { status, body } => self.api_error(status, &body),
                Failure::Network(err) => self.connection_error(err),
            })
    }

    /// Turn an HTTP error response into a message that says what to do.
    fn api_error(&self, status: StatusCode, body: &str) -> BrainError {
        let message = serde_json::from_str::<WireErrorBody>(body)
            .map(|error| error.error.message)
            .unwrap_or_else(|_| truncate_chars(body, 300));
        let hint = match status.as_u16() {
            401 => " Check your Anthropic API key.",
            403 => " This API key isn't allowed to do that.",
            404 => " Check the Claude model name in the config.",
            429 => " You've hit a rate or spending limit; wait a bit and try again.",
            529 => " Claude is overloaded right now; try again in a minute.",
            _ => "",
        };
        BrainError::Api(format!("HTTP {status}: {message}.{hint}"))
    }

    fn connection_error(&self, err: reqwest::Error) -> BrainError {
        if err.is_timeout() {
            BrainError::Connection(format!(
                "Claude took longer than {} seconds. Raise request_timeout_secs in the config.",
                self.config.request_timeout.as_secs()
            ))
        } else {
            BrainError::Connection(format!(
                "can't reach {}. Check your internet connection. ({err})",
                self.config.base_url
            ))
        }
    }
}

#[async_trait]
impl Brain for ClaudeBrain {
    fn name(&self) -> String {
        format!("claude/{}", self.config.model)
    }

    async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResponse, BrainError> {
        let body = build_request(&self.config, request);
        debug!(
            model = %self.config.model,
            messages = body.messages.len(),
            tools = body.tools.len(),
            "sending request to Claude"
        );
        let text = self.send(&body).await?;
        parse_response(&text, &self.config)
    }
}

/// Models that accept `fallbacks: "default"`. Sending it to others is an error.
fn supports_fallbacks(model: &str) -> bool {
    matches!(
        model,
        "claude-fable-5-2"
            | "claude-fable-5-1"
            | "claude-opus-5-5"
            | "claude-opus-5"
            | "claude-sonnet-5-5"
    )
}

// ---------------------------------------------------------------------------
// Building the request
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    messages: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<WireOutputConfig<'a>>,
    /// Automatic prompt caching: the API caches everything up to the end of
    /// the prompt, so the next step of the same turn re-reads it cheaply.
    cache_control: WireCacheControl,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallbacks: Option<&'static str>,
}

#[derive(Serialize)]
struct WireTool<'a> {
    name: &'a str,
    description: &'a str,
    input_schema: &'a Value,
}

#[derive(Serialize)]
struct WireOutputConfig<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<WireFormat>,
}

/// Structured output: the reply must be JSON matching `schema`.
#[derive(Serialize)]
struct WireFormat {
    #[serde(rename = "type")]
    kind: &'static str,
    schema: Value,
}

#[derive(Serialize)]
struct WireCacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
}

fn build_request<'a>(config: &'a ClaudeConfig, request: ChatRequest<'a>) -> WireRequest<'a> {
    let (system, messages) = to_wire_messages(request.messages);
    WireRequest {
        model: &config.model,
        max_tokens: config.max_tokens,
        system,
        messages,
        tools: request.tools.iter().map(to_wire_tool).collect(),
        output_config: output_config(config.effort.as_deref(), request.output_schema),
        cache_control: WireCacheControl { kind: "ephemeral" },
        fallbacks: supports_fallbacks(&config.model).then_some("default"),
    }
}

fn output_config<'a>(
    effort: Option<&'a str>,
    schema: Option<&Value>,
) -> Option<WireOutputConfig<'a>> {
    let format = schema.map(|schema| WireFormat {
        kind: "json_schema",
        schema: claude_schema(schema),
    });
    (effort.is_some() || format.is_some()).then_some(WireOutputConfig { effort, format })
}

/// Keywords Claude's structured output doesn't accept. The JSON still gets
/// checked against our Rust types after it arrives, so nothing is lost.
const UNSUPPORTED_KEYWORDS: &[&str] = &[
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "uniqueItems",
];

/// Adapt a general JSON Schema to what Claude accepts: drop unsupported
/// keywords and close every object with `additionalProperties: false`
/// (Claude requires that on all objects).
fn claude_schema(schema: &Value) -> Value {
    let mut schema = schema.clone();
    adapt_schema(&mut schema);
    schema
}

fn adapt_schema(schema: &mut Value) {
    let Value::Object(map) = schema else {
        return;
    };
    for keyword in UNSUPPORTED_KEYWORDS {
        map.remove(*keyword);
    }
    let is_object = map.contains_key("properties")
        || match map.get("type") {
            Some(Value::String(kind)) => kind == "object",
            Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
            _ => false,
        };
    if is_object {
        map.insert("additionalProperties".to_string(), json!(false));
    }

    // Walk into nested schemas. Under "properties" the *keys* are field
    // names, so only their values are schemas (a field may well be called
    // "minimum" and must survive).
    for key in ["properties", "$defs", "definitions"] {
        if let Some(Value::Object(children)) = map.get_mut(key) {
            children.values_mut().for_each(adapt_schema);
        }
    }
    for key in ["items", "not"] {
        if let Some(child) = map.get_mut(key) {
            adapt_schema(child);
        }
    }
    for key in ["anyOf", "allOf", "oneOf", "prefixItems"] {
        if let Some(Value::Array(children)) = map.get_mut(key) {
            children.iter_mut().for_each(adapt_schema);
        }
    }
}

fn to_wire_tool(spec: &ToolSpec) -> WireTool<'_> {
    WireTool {
        name: &spec.name,
        description: &spec.description,
        input_schema: &spec.parameters,
    }
}

/// Convert our conversation to Claude's shape: the system text separately,
/// then user/assistant messages made of content blocks.
fn to_wire_messages(messages: &[Message]) -> (Option<String>, Vec<Value>) {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut turns: Vec<(&'static str, Vec<Value>)> = Vec::new();

    for message in messages {
        let (role, blocks) = match message.role {
            Role::System => {
                system_parts.push(&message.content);
                continue;
            }
            Role::User => ("user", text_blocks(&message.content)),
            // A tool result is something the user's side sends back.
            Role::Tool => ("user", vec![tool_result_block(message)]),
            Role::Assistant => ("assistant", assistant_blocks(message)),
        };
        if blocks.is_empty() {
            continue; // the API rejects empty messages
        }
        // Claude wants user and assistant to take turns, so neighbours with
        // the same role (e.g. several tool results) become one message.
        match turns.last_mut() {
            Some((last_role, last_blocks)) if *last_role == role => last_blocks.extend(blocks),
            _ => turns.push((role, blocks)),
        }
    }

    let system = (!system_parts.is_empty()).then(|| system_parts.join("\n\n"));
    let messages = turns
        .into_iter()
        .map(|(role, content)| json!({ "role": role, "content": content }))
        .collect();
    (system, messages)
}

/// A text block, or nothing for empty text (the API rejects empty blocks).
fn text_blocks(text: &str) -> Vec<Value> {
    if text.trim().is_empty() {
        Vec::new()
    } else {
        vec![json!({ "type": "text", "text": text })]
    }
}

fn tool_result_block(message: &Message) -> Value {
    let content = if message.content.is_empty() {
        "(no output)"
    } else {
        message.content.as_str()
    };
    let mut block = json!({
        "type": "tool_result",
        "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
        "content": content,
    });
    // The agent starts failed tool output with "Error:". Marking it lets
    // Claude tell a failure from a result that merely mentions an error.
    if content.starts_with("Error:") {
        block["is_error"] = json!(true);
    }
    block
}

/// Our own raw reply if we have it (it may hold thinking blocks that must be
/// sent back unchanged); otherwise rebuild it from text and tool calls, e.g.
/// for a message that Ollama wrote before the user switched brains.
fn assistant_blocks(message: &Message) -> Vec<Value> {
    if let Some(ProviderContent { provider, content }) = &message.provider_content {
        if provider == PROVIDER {
            if let Some(blocks) = content.as_array() {
                return blocks.clone();
            }
        }
    }
    let mut blocks = text_blocks(&message.content);
    for call in &message.tool_calls {
        let input = if call.arguments.is_object() {
            call.arguments.clone()
        } else {
            json!({}) // Claude only accepts an object here
        };
        blocks.push(json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.name,
            "input": input,
        }));
    }
    blocks
}

// ---------------------------------------------------------------------------
// Reading the response
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct WireResponse {
    /// The model that actually answered (differs from ours after a fallback).
    #[serde(default)]
    model: String,
    content: Vec<Value>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    stop_details: Option<WireStopDetails>,
    usage: WireUsage,
}

#[derive(Deserialize)]
struct WireStopDetails {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    explanation: Option<String>,
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct WireErrorBody {
    error: WireErrorDetail,
}

#[derive(Deserialize)]
struct WireErrorDetail {
    message: String,
}

fn parse_response(text: &str, config: &ClaudeConfig) -> Result<ChatResponse, BrainError> {
    let wire: WireResponse = serde_json::from_str(text).map_err(|err| {
        BrainError::InvalidResponse(format!(
            "{err}; the response started with: {}",
            truncate_chars(text, 200)
        ))
    })?;

    // Always look at why the model stopped before trusting the content.
    match wire.stop_reason.as_deref() {
        Some("refusal") => {
            let details = wire.stop_details.unwrap_or(WireStopDetails {
                category: None,
                explanation: None,
            });
            let reason = match (details.category, details.explanation) {
                (_, Some(explanation)) => explanation,
                (Some(category), None) => format!("category '{category}'"),
                (None, None) => "no reason given".to_string(),
            };
            return Err(BrainError::Refused(reason));
        }
        Some("max_tokens") => {
            return Err(BrainError::Api(format!(
                "the reply was cut off at max_tokens = {}. Raise max_tokens in the \
                 [brain.claude] config, or ask for something shorter.",
                config.max_tokens
            )));
        }
        _ => {}
    }

    let mut text_parts: Vec<&str> = Vec::new();
    let mut calls = Vec::new();
    for block in &wire.content {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    text_parts.push(text);
                }
            }
            Some("tool_use") => calls.push(ToolCall {
                id: string_field(block, "id"),
                name: string_field(block, "name"),
                arguments: normalize_args(block.get("input").cloned().unwrap_or(json!({}))),
            }),
            // thinking, fallback and other blocks: kept in the raw copy only.
            _ => {}
        }
    }

    let mut message = Message::assistant_with_tools(text_parts.join("\n").trim(), calls);
    message.provider_content = Some(ProviderContent {
        provider: PROVIDER.to_string(),
        content: Value::Array(wire.content),
    });

    let mut usage = Usage {
        input_tokens: wire.usage.input_tokens,
        output_tokens: wire.usage.output_tokens,
        cache_read_tokens: wire.usage.cache_read_input_tokens.unwrap_or(0),
        cache_write_tokens: wire.usage.cache_creation_input_tokens.unwrap_or(0),
        cost_usd: None,
    };
    // Price by the model that answered; fall back to the one we asked for.
    let model = if wire.model.is_empty() {
        config.model.as_str()
    } else {
        wire.model.as_str()
    };
    usage.cost_usd = claude_price(model).map(|price| price.cost(&usage));

    Ok(ChatResponse {
        message,
        usage: Some(usage),
    })
}

fn string_field(block: &Value, key: &str) -> String {
    block
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: json!({"q": "x"}),
        }
    }

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: "does a thing".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    #[test]
    fn system_text_goes_to_its_own_field() {
        let (system, messages) =
            to_wire_messages(&[Message::system("be nice"), Message::user("hi")]);
        assert_eq!(system.as_deref(), Some("be nice"));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"][0]["text"], "hi");
    }

    #[test]
    fn tool_results_of_one_step_share_one_user_message() {
        let a = call("toolu_1", "find_files");
        let b = call("toolu_2", "system_time");
        let (_, messages) = to_wire_messages(&[
            Message::user("do two things"),
            Message::assistant_with_tools("", vec![a.clone(), b.clone()]),
            Message::tool_result(&a, "found it"),
            Message::tool_result(&b, "Error: clock broke"),
        ]);
        assert_eq!(messages.len(), 3);
        let assistant = &messages[1]["content"];
        assert_eq!(
            assistant.as_array().unwrap().len(),
            2,
            "empty text is dropped"
        );
        assert_eq!(assistant[0]["type"], "tool_use");
        assert_eq!(assistant[0]["id"], "toolu_1");

        let results = messages[2]["content"].as_array().unwrap();
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["tool_use_id"], "toolu_1");
        assert!(results[0].get("is_error").is_none());
        assert_eq!(results[1]["is_error"], true);
    }

    #[test]
    fn replays_our_raw_blocks_unchanged() {
        let raw = json!([
            {"type": "thinking", "thinking": "", "signature": "sig123"},
            {"type": "text", "text": "Checking."},
        ]);
        let mut message = Message::assistant("Checking.");
        message.provider_content = Some(ProviderContent {
            provider: PROVIDER.into(),
            content: raw.clone(),
        });
        let (_, messages) = to_wire_messages(&[Message::user("hi"), message]);
        assert_eq!(messages[1]["content"], raw);
    }

    #[test]
    fn ignores_raw_blocks_from_other_providers() {
        let mut message = Message::assistant("hello");
        message.provider_content = Some(ProviderContent {
            provider: "someone-else".into(),
            content: json!([{"type": "weird"}]),
        });
        let (_, messages) = to_wire_messages(&[Message::user("hi"), message]);
        assert_eq!(
            messages[1]["content"],
            json!([{"type": "text", "text": "hello"}])
        );
    }

    #[test]
    fn request_has_caching_effort_and_fallbacks_but_no_temperature() {
        let config = ClaudeConfig::default();
        let messages = [Message::user("hi")];
        let tools = [spec("system_time")];
        let body = build_request(
            &config,
            ChatRequest {
                messages: &messages,
                tools: &tools,
                output_schema: None,
            },
        );
        let value = serde_json::to_value(&body).unwrap();
        assert_eq!(value["model"], "claude-opus-5-5");
        assert_eq!(value["cache_control"]["type"], "ephemeral");
        assert_eq!(value["output_config"]["effort"], "medium");
        assert_eq!(value["fallbacks"], "default");
        assert_eq!(value["tools"][0]["input_schema"]["type"], "object");
        assert!(value.get("temperature").is_none());
        assert!(value.get("system").is_none());
    }

    #[test]
    fn older_models_get_no_fallbacks_field() {
        let config = ClaudeConfig {
            model: "claude-haiku-4-5".into(),
            effort: None,
            ..ClaudeConfig::default()
        };
        let messages = [Message::user("hi")];
        let body = build_request(
            &config,
            ChatRequest {
                messages: &messages,
                tools: &[],
                output_schema: None,
            },
        );
        let value = serde_json::to_value(&body).unwrap();
        assert!(value.get("fallbacks").is_none());
        assert!(value.get("output_config").is_none());
        assert!(value.get("tools").is_none());
    }

    #[test]
    fn a_schema_becomes_structured_output_next_to_effort() {
        let config = ClaudeConfig::default();
        let messages = [Message::user("three colours")];
        let schema = json!({"type": "object", "properties": {"colours": {"type": "array"}}});
        let body = build_request(
            &config,
            ChatRequest {
                messages: &messages,
                tools: &[],
                output_schema: Some(&schema),
            },
        );
        let value = serde_json::to_value(&body).unwrap();
        let output = &value["output_config"];
        assert_eq!(output["effort"], "medium");
        assert_eq!(output["format"]["type"], "json_schema");
        assert_eq!(output["format"]["schema"]["additionalProperties"], false);
    }

    #[test]
    fn schemas_are_adapted_to_what_claude_accepts() {
        let schema = json!({
            "type": "object",
            "properties": {
                "questions": {
                    "type": "array",
                    "minItems": 5,
                    "items": {
                        "type": "object",
                        "properties": {
                            "text": {"type": "string", "maxLength": 300},
                            "minimum": {"type": "integer", "minimum": 0}
                        },
                        "additionalProperties": true
                    }
                }
            }
        });
        let adapted = claude_schema(&schema);
        let questions = &adapted["properties"]["questions"];
        assert_eq!(adapted["additionalProperties"], false);
        assert!(questions.get("minItems").is_none());
        let item = &questions["items"];
        assert_eq!(item["additionalProperties"], false, "true is replaced");
        assert!(item["properties"]["text"].get("maxLength").is_none());
        // A *field* called "minimum" stays; only the keyword inside it goes.
        let field = &item["properties"]["minimum"];
        assert_eq!(field["type"], "integer");
        assert!(field.get("minimum").is_none());
    }

    #[test]
    fn parses_a_reply_with_thinking_and_a_tool_call() {
        let body = r#"{
            "id": "msg_1", "type": "message", "role": "assistant",
            "model": "claude-opus-5-5",
            "content": [
                {"type": "thinking", "thinking": "", "signature": "abc"},
                {"type": "text", "text": "Let me look."},
                {"type": "tool_use", "id": "toolu_9", "name": "find_files",
                 "input": {"query": "resume"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 1000, "output_tokens": 100,
                      "cache_read_input_tokens": 5000, "cache_creation_input_tokens": 0}
        }"#;
        let response = parse_response(body, &ClaudeConfig::default()).unwrap();
        let message = &response.message;
        assert_eq!(message.content, "Let me look.");
        assert_eq!(message.tool_calls.len(), 1);
        assert_eq!(message.tool_calls[0].id, "toolu_9");
        assert_eq!(message.tool_calls[0].arguments, json!({"query": "resume"}));
        let raw = message.provider_content.as_ref().unwrap();
        assert_eq!(raw.provider, PROVIDER);
        assert_eq!(raw.content.as_array().unwrap().len(), 3, "thinking kept");

        let usage = response.usage.unwrap();
        assert_eq!(usage.cache_read_tokens, 5000);
        // 1000 x $4 + 100 x $20 + 5000 x $0.20, per million tokens
        let expected = (4_000.0 + 2_000.0 + 1_000.0) / 1_000_000.0;
        assert!((usage.cost_usd.unwrap() - expected).abs() < 1e-12);
    }

    #[test]
    fn a_refusal_is_an_error_with_the_reason() {
        let body = r#"{"model": "claude-opus-5-5", "content": [],
            "stop_reason": "refusal",
            "stop_details": {"type": "refusal", "category": "cyber", "explanation": null},
            "usage": {"input_tokens": 10, "output_tokens": 0}}"#;
        match parse_response(body, &ClaudeConfig::default()) {
            Err(BrainError::Refused(reason)) => assert!(reason.contains("cyber")),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_cut_off_reply_is_an_error() {
        let body = r#"{"model": "claude-opus-5-5",
            "content": [{"type": "text", "text": "Once upon a"}],
            "stop_reason": "max_tokens",
            "usage": {"input_tokens": 10, "output_tokens": 16000}}"#;
        let err = parse_response(body, &ClaudeConfig::default()).unwrap_err();
        assert!(err.to_string().contains("max_tokens"));
    }

    #[test]
    fn unknown_models_have_no_cost() {
        let config = ClaudeConfig {
            model: "claude-future-9".into(),
            ..ClaudeConfig::default()
        };
        let body = r#"{"model": "claude-future-9",
            "content": [{"type": "text", "text": "hi"}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 2}}"#;
        let usage = parse_response(body, &config).unwrap().usage.unwrap();
        assert_eq!(usage.cost_usd, None);
    }

    #[test]
    fn debug_output_hides_the_api_key() {
        let config = ClaudeConfig {
            api_key: "sk-ant-secret".into(),
            ..ClaudeConfig::default()
        };
        let printed = format!("{config:?}");
        assert!(!printed.contains("sk-ant-secret"));
        assert!(printed.contains("<hidden>"));
    }

    #[test]
    fn needs_an_api_key() {
        assert!(ClaudeBrain::new(ClaudeConfig::default()).is_err());
    }

    #[test]
    fn rejects_placeholder_keys_with_a_clear_message() {
        for placeholder in ["your-key", "PASTE-YOUR-KEY-HERE", "<your-api-key>"] {
            let config = ClaudeConfig {
                api_key: placeholder.into(),
                ..ClaudeConfig::default()
            };
            let err = ClaudeBrain::new(config).err().expect("should be rejected");
            assert!(err.to_string().contains("placeholder"), "for {placeholder}");
        }
        let real_looking = ClaudeConfig {
            api_key: "sk-ant-api03-abc".into(),
            ..ClaudeConfig::default()
        };
        assert!(ClaudeBrain::new(real_looking).is_ok());
    }
}
