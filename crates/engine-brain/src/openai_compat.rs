//! OpenAI-compatible brain: one client for every service that speaks the
//! OpenAI "chat completions" format.
//!
//! Many hosts of open models (Llama, Qwen, Gemma, DeepSeek...) and Google's
//! Gemini offer this same API, so one implementation covers them all; only
//! the address, key and model name change. See [`Provider`] for the presets.
//!
//! API used: `POST {base_url}/chat/completions` and `GET {base_url}/models`.
//!
//! Differences between services that the code below smooths over:
//! - Not every service supports strict JSON-schema output. If a request
//!   with a schema is rejected, we retry once in plain "JSON mode" with the
//!   schema written into the instructions instead ([`OpenAiCompatBrain::chat`]).
//!   `ask_structured` checks the result either way.
//! - Some models write `<think>...</think>` before answering; it's removed.
//! - Some services attach extra fields to replies (e.g. Gemini's thinking
//!   signatures on tool calls) that must be sent back unchanged, so we keep
//!   each raw reply in `Message::provider_content` and replay it as-is.

use std::{fmt, time::Duration};

use async_trait::async_trait;
use engine_core::{
    Brain, BrainError, ChatRequest, ChatResponse, Message, ProviderContent, Role, ToolCall,
    ToolSpec, Usage, normalize_args, text::truncate_chars,
};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{debug, info};

use crate::{
    http::{DEFAULT_RETRIES, Failure, is_placeholder_key, send_with_retries},
    ollama::strip_think_tags,
};

/// Tag stored in `ProviderContent` so we only replay our own raw replies.
const PROVIDER: &str = "openai-compat";

/// Services we know the address of. Any other OpenAI-compatible service
/// works too: use [`OpenAiCompatConfig`] with its URL directly.
///
/// The addresses were correct in November 2026; if one stops working, check
/// the service's docs for its "OpenAI compatibility" page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    /// Fast hosted open models; free tier. Keys at console.groq.com.
    Groq,
    /// Google's Gemini models; free tier. Keys at aistudio.google.com.
    Gemini,
    /// One key for hundreds of models, some free. Keys at openrouter.ai.
    OpenRouter,
    /// Hosted open models. Keys at api.together.xyz.
    Together,
}

impl Provider {
    /// Parse a name like `"groq"` (as typed in `--brain groq:MODEL`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "groq" => Some(Self::Groq),
            "gemini" | "google" => Some(Self::Gemini),
            "openrouter" => Some(Self::OpenRouter),
            "together" => Some(Self::Together),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Groq => "groq",
            Self::Gemini => "gemini",
            Self::OpenRouter => "openrouter",
            Self::Together => "together",
        }
    }

    pub fn base_url(self) -> &'static str {
        match self {
            Self::Groq => "https://api.groq.com/openai/v1",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Together => "https://api.together.xyz/v1",
        }
    }

    /// The environment variable that holds this service's API key.
    pub fn api_key_env(self) -> &'static str {
        match self {
            Self::Groq => "GROQ_API_KEY",
            Self::Gemini => "GEMINI_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
            Self::Together => "TOGETHER_API_KEY",
        }
    }

    /// Where to create a key, for error messages.
    pub fn key_page(self) -> &'static str {
        match self {
            Self::Groq => "console.groq.com",
            Self::Gemini => "aistudio.google.com",
            Self::OpenRouter => "openrouter.ai",
            Self::Together => "api.together.xyz",
        }
    }
}

/// Settings for an OpenAI-compatible brain.
#[derive(Clone)]
pub struct OpenAiCompatConfig {
    /// Short label for logs and the UI, e.g. `"groq"`.
    pub label: String,
    /// Address up to and including the version, e.g.
    /// `https://api.groq.com/openai/v1`.
    pub base_url: String,
    /// The secret API key. Comes from an environment variable, never a file.
    pub api_key: String,
    /// Model name exactly as the service lists it.
    pub model: String,
    /// `None` uses the service's default (some models reject other values).
    pub temperature: Option<f32>,
    /// Longest reply in tokens. `None` uses the service's default.
    pub max_tokens: Option<u32>,
    pub request_timeout: Duration,
    /// Extra tries on rate limits and server trouble. Set it to 0 when a
    /// fallback brain is standing by: moving on beats waiting.
    pub max_retries: u32,
}

impl OpenAiCompatConfig {
    /// Settings for one of the known services.
    pub fn for_provider(provider: Provider, api_key: String, model: impl Into<String>) -> Self {
        Self {
            label: provider.name().to_string(),
            base_url: provider.base_url().to_string(),
            api_key,
            model: model.into(),
            temperature: None,
            max_tokens: None,
            request_timeout: Duration::from_secs(300),
            max_retries: DEFAULT_RETRIES,
        }
    }
}

// Written by hand so the API key can never end up in a log.
impl fmt::Debug for OpenAiCompatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiCompatConfig")
            .field("label", &self.label)
            .field("base_url", &self.base_url)
            .field("api_key", &"<hidden>")
            .field("model", &self.model)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("request_timeout", &self.request_timeout)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

/// A [`Brain`] for any OpenAI-compatible chat completions API.
pub struct OpenAiCompatBrain {
    config: OpenAiCompatConfig,
    client: reqwest::Client,
}

impl OpenAiCompatBrain {
    pub fn new(config: OpenAiCompatConfig) -> Result<Self, BrainError> {
        let key = config.api_key.trim();
        if key.is_empty() {
            return Err(BrainError::Setup(format!(
                "no API key was given for {}",
                config.label
            )));
        }
        if is_placeholder_key(key) {
            return Err(BrainError::Setup(format!(
                "the saved {} API key is placeholder text, not a real key. Run setx again \
                 with your real key",
                config.label
            )));
        }
        let client = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|err| BrainError::Connection(err.to_string()))?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &OpenAiCompatConfig {
        &self.config
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.config.base_url.trim_end_matches('/'))
    }

    /// Names of the models this key can use (`GET /models`), sorted.
    pub async fn list_models(&self) -> Result<Vec<String>, BrainError> {
        #[derive(Deserialize)]
        struct Models {
            data: Vec<Model>,
        }
        #[derive(Deserialize)]
        struct Model {
            id: String,
        }

        let url = self.url("/models");
        let body = send_with_retries(&self.config.label, self.config.max_retries, || {
            self.client.get(&url).bearer_auth(&self.config.api_key)
        })
        .await
        .map_err(|failure| self.failure_to_error(failure))?;
        let models: Models = serde_json::from_str(&body).map_err(|err| {
            BrainError::InvalidResponse(format!("{err}; got: {}", truncate_chars(&body, 200)))
        })?;
        let mut names: Vec<String> = models
            .data
            .into_iter()
            // Gemini lists models as "models/gemini-...", but chat requests
            // take the name without the prefix.
            .map(|model| model.id.trim_start_matches("models/").to_string())
            .collect();
        names.sort();
        Ok(names)
    }

    async fn post(&self, body: &Value) -> Result<String, Failure> {
        let url = self.url("/chat/completions");
        send_with_retries(&self.config.label, self.config.max_retries, || {
            self.client
                .post(&url)
                .bearer_auth(&self.config.api_key)
                .json(body)
        })
        .await
    }

    fn failure_to_error(&self, failure: Failure) -> BrainError {
        match failure {
            Failure::Status { status, body } => {
                let message = error_message(&body);
                let hint = match status.as_u16() {
                    401 | 403 => format!(" Check your {} API key.", self.config.label),
                    404 => format!(
                        " Check the model name '{}' (list them with --list-models).",
                        self.config.model
                    ),
                    429 => " Rate limit reached (free tiers allow only so many requests a \
                            minute or day); wait a bit and try again."
                        .to_string(),
                    _ => String::new(),
                };
                BrainError::Api(format!(
                    "{} HTTP {status}: {message}.{hint}",
                    self.config.label
                ))
            }
            Failure::Network(err) if err.is_timeout() => BrainError::Connection(format!(
                "{} took longer than {} seconds",
                self.config.label,
                self.config.request_timeout.as_secs()
            )),
            Failure::Network(err) => BrainError::Connection(format!(
                "can't reach {}. Check your internet connection. ({err})",
                self.config.base_url
            )),
        }
    }
}

#[async_trait]
impl Brain for OpenAiCompatBrain {
    fn name(&self) -> String {
        format!("{}/{}", self.config.label, self.config.model)
    }

    async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResponse, BrainError> {
        let body = build_request(&self.config, request, SchemaMode::Strict);
        debug!(model = %self.config.model, messages = request.messages.len(), "sending chat request");
        let text = match self.post(&body).await {
            Ok(text) => text,
            // A 400 on a request with a schema usually means "this model
            // can't do schema output". Try once more in plain JSON mode.
            Err(Failure::Status {
                status,
                body: error,
            }) if status == StatusCode::BAD_REQUEST && request.output_schema.is_some() => {
                info!(error = %error_message(&error), "schema output rejected; retrying in JSON mode");
                let body = build_request(&self.config, request, SchemaMode::InPrompt);
                self.post(&body)
                    .await
                    .map_err(|failure| self.failure_to_error(failure))?
            }
            Err(failure) => return Err(self.failure_to_error(failure)),
        };
        parse_response(&text)
    }
}

/// The `message` inside an OpenAI-style error body, or the start of the body.
fn error_message(body: &str) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: ErrorDetail,
    }
    #[derive(Deserialize)]
    struct ErrorDetail {
        message: String,
    }
    // Some services wrap the error in a list.
    let body_trimmed = body.trim();
    let single = body_trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(body_trimmed);
    serde_json::from_str::<ErrorBody>(single)
        .map(|error| error.error.message)
        .unwrap_or_else(|_| truncate_chars(body, 300))
}

// ---------------------------------------------------------------------------
// Building the request
// ---------------------------------------------------------------------------

/// How to ask for structured output.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SchemaMode {
    /// `response_format: json_schema`: the service enforces the schema.
    Strict,
    /// `response_format: json_object` and the schema in the instructions,
    /// for services or models without schema support.
    InPrompt,
}

fn build_request(config: &OpenAiCompatConfig, request: ChatRequest<'_>, mode: SchemaMode) -> Value {
    let mut messages: Vec<Value> = request.messages.iter().map(to_wire).collect();
    let mut body = json!({
        "model": config.model,
        "messages": [],
    });

    if let Some(schema) = request.output_schema {
        match mode {
            SchemaMode::Strict => {
                body["response_format"] = json!({
                    "type": "json_schema",
                    "json_schema": {"name": "reply", "schema": schema},
                });
            }
            SchemaMode::InPrompt => {
                body["response_format"] = json!({"type": "json_object"});
                add_schema_to_instructions(&mut messages, schema);
            }
        }
    }
    body["messages"] = Value::Array(messages);
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(to_wire_tool).collect();
    }
    if let Some(temperature) = config.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(max_tokens) = config.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    body
}

/// Put the schema into the first system message (or a new one at the top):
/// some services only accept a system message in first place.
fn add_schema_to_instructions(messages: &mut Vec<Value>, schema: &Value) {
    let note = format!(
        "\n\nReply with a single JSON object that follows this JSON Schema exactly:\n{schema}"
    );
    match messages.first_mut() {
        Some(first) if first["role"] == "system" => {
            let text = first["content"].as_str().unwrap_or_default().to_string();
            first["content"] = json!(format!("{text}{note}"));
        }
        _ => messages.insert(0, json!({"role": "system", "content": note.trim_start()})),
    }
}

fn to_wire_tool(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.parameters,
        }
    })
}

fn to_wire(message: &Message) -> Value {
    match message.role {
        Role::System => json!({"role": "system", "content": message.content}),
        Role::User => json!({"role": "user", "content": message.content}),
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": message.tool_call_id.clone().unwrap_or_default(),
            "content": message.content,
        }),
        Role::Assistant => {
            // Our own raw reply, replayed unchanged (keeps extra fields).
            if let Some(ProviderContent { provider, content }) = &message.provider_content {
                if provider == PROVIDER && content.is_object() {
                    return content.clone();
                }
            }
            let mut wire = json!({"role": "assistant", "content": message.content});
            if !message.tool_calls.is_empty() {
                // With tool calls, empty text is sent as null, which every
                // service accepts.
                if message.content.is_empty() {
                    wire["content"] = Value::Null;
                }
                wire["tool_calls"] = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {
                                "name": call.name,
                                // The OpenAI format sends arguments as a JSON *string*.
                                "arguments": call.arguments.to_string(),
                            }
                        })
                    })
                    .collect();
            }
            wire
        }
    }
}

// ---------------------------------------------------------------------------
// Reading the response
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct WireResponse {
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireChoice {
    message: Value,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<WirePromptDetails>,
}

#[derive(Deserialize)]
struct WirePromptDetails {
    #[serde(default)]
    cached_tokens: u64,
}

fn parse_response(text: &str) -> Result<ChatResponse, BrainError> {
    let wire: WireResponse = serde_json::from_str(text).map_err(|err| {
        BrainError::InvalidResponse(format!(
            "{err}; the response started with: {}",
            truncate_chars(text, 200)
        ))
    })?;
    let choice = wire
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| BrainError::InvalidResponse("the reply had no choices".to_string()))?;

    match choice.finish_reason.as_deref() {
        Some("length") => {
            return Err(BrainError::Api(
                "the reply was cut off because it hit the length limit; ask for less, or \
                 use a model with a bigger output limit"
                    .to_string(),
            ));
        }
        Some("content_filter") => {
            return Err(BrainError::Refused(
                "the service's content filter".to_string(),
            ));
        }
        _ => {}
    }

    let raw = choice.message;
    let content = strip_think_tags(
        raw.get("content")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let calls: Vec<ToolCall> = raw
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .map(|call| ToolCall {
                    id: call
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    name: call["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    // Arguments arrive as a JSON string; normalize_args parses it.
                    arguments: normalize_args(
                        call["function"]
                            .get("arguments")
                            .cloned()
                            .unwrap_or(json!({})),
                    ),
                })
                // Calls to unknown tools are kept: the agent tells the model
                // the tool doesn't exist, which works better than silence.
                .collect()
        })
        .unwrap_or_default();

    let mut message = Message::assistant_with_tools(content, calls);
    message.provider_content = Some(ProviderContent {
        provider: PROVIDER.to_string(),
        content: raw,
    });

    let usage = wire.usage.map(|usage| {
        let cached = usage
            .prompt_tokens_details
            .map(|details| details.cached_tokens)
            .unwrap_or(0)
            .min(usage.prompt_tokens);
        Usage {
            input_tokens: usage.prompt_tokens - cached,
            output_tokens: usage.completion_tokens,
            cache_read_tokens: cached,
            cache_write_tokens: 0,
            // Prices differ per service and model (and free tiers cost
            // nothing), so we don't guess: the cost shows as "unknown".
            cost_usd: None,
        }
    });

    Ok(ChatResponse { message, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> OpenAiCompatConfig {
        OpenAiCompatConfig::for_provider(Provider::Groq, "gsk_test".into(), "some-model")
    }

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: "does a thing".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn request<'a>(
        messages: &'a [Message],
        tools: &'a [ToolSpec],
        schema: Option<&'a Value>,
    ) -> ChatRequest<'a> {
        ChatRequest {
            messages,
            tools,
            output_schema: schema,
        }
    }

    #[test]
    fn presets_know_their_address_and_key_variable() {
        let gemini = Provider::from_name("Gemini").unwrap();
        assert_eq!(gemini.api_key_env(), "GEMINI_API_KEY");
        assert!(
            gemini
                .base_url()
                .starts_with("https://generativelanguage.googleapis.com")
        );
        assert_eq!(Provider::from_name("groq"), Some(Provider::Groq));
        assert_eq!(Provider::from_name("nope"), None);
    }

    #[test]
    fn conversation_with_tools_uses_the_openai_shape() {
        let call = ToolCall {
            id: "call_1".into(),
            name: "system_time".into(),
            arguments: json!({"zone": "IST"}),
        };
        let messages = [
            Message::system("be nice"),
            Message::user("time?"),
            Message::assistant_with_tools("", vec![call.clone()]),
            Message::tool_result(&call, "12:00"),
        ];
        let tools = [spec("system_time")];
        let body = build_request(
            &config(),
            request(&messages, &tools, None),
            SchemaMode::Strict,
        );

        let wire = body["messages"].as_array().unwrap();
        assert_eq!(wire[0]["role"], "system");
        assert_eq!(
            wire[2]["content"],
            Value::Null,
            "empty text with tool calls is null"
        );
        let function = &wire[2]["tool_calls"][0]["function"];
        assert_eq!(
            function["arguments"], r#"{"zone":"IST"}"#,
            "arguments are a string"
        );
        assert_eq!(wire[3]["role"], "tool");
        assert_eq!(wire[3]["tool_call_id"], "call_1");
        assert_eq!(body["tools"][0]["function"]["name"], "system_time");
        assert!(body.get("response_format").is_none());
        assert!(
            body.get("temperature").is_none(),
            "service default unless set"
        );
    }

    #[test]
    fn schema_goes_in_response_format_or_into_the_instructions() {
        let messages = [Message::system("You write papers."), Message::user("go")];
        let schema = json!({"type": "object", "properties": {"q": {"type": "string"}}});

        let strict = build_request(
            &config(),
            request(&messages, &[], Some(&schema)),
            SchemaMode::Strict,
        );
        assert_eq!(strict["response_format"]["type"], "json_schema");
        assert_eq!(strict["response_format"]["json_schema"]["schema"], schema);

        let fallback = build_request(
            &config(),
            request(&messages, &[], Some(&schema)),
            SchemaMode::InPrompt,
        );
        assert_eq!(fallback["response_format"]["type"], "json_object");
        let system = fallback["messages"][0]["content"].as_str().unwrap();
        assert!(system.starts_with("You write papers."));
        assert!(system.contains("JSON Schema") && system.contains("\"q\""));
    }

    #[test]
    fn schema_note_becomes_the_first_message_when_there_is_no_system_message() {
        let mut messages = vec![json!({"role": "user", "content": "go"})];
        add_schema_to_instructions(&mut messages, &json!({"type": "object"}));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
    }

    #[test]
    fn parses_text_tool_calls_and_usage() {
        let body = r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "<think>hmm</think>Checking.",
                    "tool_calls": [{"id": "call_9", "type": "function",
                        "function": {"name": "system_time", "arguments": "{\"zone\":\"IST\"}"},
                        "extra_content": {"google": {"thought_signature": "abc"}}}]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 100, "completion_tokens": 20,
                      "prompt_tokens_details": {"cached_tokens": 60}}
        }"#;
        let response = parse_response(body).unwrap();
        let message = &response.message;
        assert_eq!(message.content, "Checking.", "think block removed");
        assert_eq!(message.tool_calls[0].id, "call_9");
        assert_eq!(message.tool_calls[0].arguments, json!({"zone": "IST"}));

        // The raw reply is replayed unchanged, extra fields included.
        let replayed = to_wire(message);
        assert_eq!(
            replayed["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "abc"
        );

        let usage = response.usage.unwrap();
        assert_eq!(usage.input_tokens, 40);
        assert_eq!(usage.cache_read_tokens, 60);
        assert_eq!(usage.output_tokens, 20);
        assert_eq!(usage.cost_usd, None);
    }

    #[test]
    fn length_and_filter_stops_are_errors() {
        let cut = r#"{"choices": [{"message": {"role": "assistant", "content": "{\"q\":"},
                       "finish_reason": "length"}]}"#;
        assert!(
            parse_response(cut)
                .unwrap_err()
                .to_string()
                .contains("length")
        );
        let filtered = r#"{"choices": [{"message": {"role": "assistant", "content": ""},
                            "finish_reason": "content_filter"}]}"#;
        assert!(matches!(
            parse_response(filtered),
            Err(BrainError::Refused(_))
        ));
    }

    #[test]
    fn reads_error_messages_in_both_shapes() {
        assert_eq!(
            error_message(r#"{"error": {"message": "bad model"}}"#),
            "bad model"
        );
        assert_eq!(
            error_message(r#"[{"error": {"message": "quota"}}]"#),
            "quota"
        );
        assert_eq!(error_message("plain text"), "plain text");
    }

    #[test]
    fn rejects_missing_and_placeholder_keys_and_hides_the_key() {
        let mut empty = config();
        empty.api_key = String::new();
        assert!(OpenAiCompatBrain::new(empty).is_err());

        let mut placeholder = config();
        placeholder.api_key = "PASTE-YOUR-KEY-HERE".into();
        let err = OpenAiCompatBrain::new(placeholder).err().unwrap();
        assert!(err.to_string().contains("placeholder"));

        let printed = format!("{:?}", config());
        assert!(!printed.contains("gsk_test"));
    }
}
