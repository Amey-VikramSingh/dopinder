//! Ollama brain: talks to a local Ollama server over its HTTP API.
//!
//! API used: `POST /api/chat` with `stream: false` and a `tools` list.
//! Docs: https://github.com/ollama/ollama/blob/main/docs/api.md
//!
//! The `Wire*` structs mirror Ollama's JSON exactly. They are private:
//! the rest of the engine only sees `engine_core::Message`.

use std::time::Duration;

use async_trait::async_trait;
use engine_core::{
    Brain, BrainError, ChatRequest, ChatResponse, Message, Role, ToolCall, ToolSpec, Usage,
    normalize_args, text::truncate_chars,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::debug;

/// Settings for the Ollama brain.
#[derive(Debug, Clone)]
pub struct OllamaConfig {
    /// Where Ollama listens. Default `http://localhost:11434`.
    pub base_url: String,
    /// Model name as shown by `ollama list`, e.g. `qwen2.5:7b`.
    pub model: String,
    /// 0 = focused and repeatable, 1 = creative. Low is better for tool use.
    pub temperature: f32,
    /// Context window in tokens. Ollama's default is small, so we raise it.
    pub num_ctx: Option<u32>,
    /// How long one request may take (big models on CPU can be slow).
    pub request_timeout: Duration,
    /// How long Ollama keeps the model loaded after a request, e.g. "30m".
    pub keep_alive: Option<String>,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        Self {
            base_url: "http://localhost:11434".to_string(),
            model: "qwen2.5:7b".to_string(),
            temperature: 0.3,
            num_ctx: Some(8192),
            request_timeout: Duration::from_secs(300),
            keep_alive: Some("30m".to_string()),
        }
    }
}

/// A [`Brain`] backed by Ollama.
pub struct OllamaBrain {
    config: OllamaConfig,
    client: reqwest::Client,
}

impl OllamaBrain {
    pub fn new(config: OllamaConfig) -> Result<Self, BrainError> {
        let client = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|err| BrainError::Connection(err.to_string()))?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &OllamaConfig {
        &self.config
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.config.base_url.trim_end_matches('/'), path)
    }

    /// Names of the models downloaded in Ollama (`ollama list`).
    pub async fn list_models(&self) -> Result<Vec<String>, BrainError> {
        #[derive(Deserialize)]
        struct Tags {
            #[serde(default)]
            models: Vec<TagModel>,
        }
        #[derive(Deserialize)]
        struct TagModel {
            name: String,
        }

        let response = self
            .client
            .get(self.url("/api/tags"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|err| self.connection_error(err))?;
        if !response.status().is_success() {
            return Err(BrainError::Api(format!("HTTP {}", response.status())));
        }
        let tags: Tags = response
            .json()
            .await
            .map_err(|err| BrainError::InvalidResponse(err.to_string()))?;
        Ok(tags.models.into_iter().map(|model| model.name).collect())
    }

    /// Whether the configured model has been downloaded.
    pub async fn has_model(&self) -> Result<bool, BrainError> {
        let wanted = &self.config.model;
        let models = self.list_models().await?;
        Ok(models.iter().any(|name| {
            name == wanted || (!wanted.contains(':') && *name == format!("{wanted}:latest"))
        }))
    }

    /// Turn a low-level HTTP error into a message that says what to do.
    fn connection_error(&self, err: reqwest::Error) -> BrainError {
        if err.is_connect() {
            BrainError::Connection(format!(
                "can't reach Ollama at {}. Is it running? Start the Ollama app, or run `ollama serve`. ({err})",
                self.config.base_url
            ))
        } else if err.is_timeout() {
            BrainError::Connection(format!(
                "Ollama took longer than {} seconds. Try a smaller model, or raise \
                 request_timeout_secs in the config.",
                self.config.request_timeout.as_secs()
            ))
        } else {
            BrainError::Connection(err.to_string())
        }
    }
}

#[async_trait]
impl Brain for OllamaBrain {
    fn name(&self) -> String {
        format!("ollama/{}", self.config.model)
    }

    async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResponse, BrainError> {
        let body = WireRequest {
            model: &self.config.model,
            messages: request.messages.iter().map(to_wire).collect(),
            tools: request.tools.iter().map(WireTool::from_spec).collect(),
            stream: false,
            options: WireOptions {
                temperature: self.config.temperature,
                num_ctx: self.config.num_ctx,
            },
            keep_alive: self.config.keep_alive.as_deref(),
            format: request.output_schema,
        };
        debug!(
            model = %self.config.model,
            messages = body.messages.len(),
            tools = body.tools.len(),
            "sending chat request to Ollama"
        );

        let response = self
            .client
            .post(self.url("/api/chat"))
            .json(&body)
            .send()
            .await
            .map_err(|err| self.connection_error(err))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|err| self.connection_error(err))?;

        if !status.is_success() {
            let message = match serde_json::from_str::<WireError>(&text) {
                Ok(error) => error.error,
                Err(_) => truncate_chars(&text, 300),
            };
            if status == StatusCode::NOT_FOUND {
                return Err(BrainError::Api(format!(
                    "{message}. Download the model with: ollama pull {}",
                    self.config.model
                )));
            }
            return Err(BrainError::Api(format!("HTTP {status}: {message}")));
        }

        let wire: WireResponse = serde_json::from_str(&text).map_err(|err| {
            BrainError::InvalidResponse(format!(
                "{err}; the response started with: {}",
                truncate_chars(&text, 200)
            ))
        })?;
        let usage = match (wire.prompt_eval_count, wire.eval_count) {
            (None, None) => None,
            (input, output) => Some(Usage {
                input_tokens: input.unwrap_or(0),
                output_tokens: output.unwrap_or(0),
                // A local model costs nothing per token.
                cost_usd: Some(0.0),
                ..Usage::default()
            }),
        };
        Ok(ChatResponse {
            message: from_wire(wire.message, request.tools),
            usage,
        })
    }
}

// ---------------------------------------------------------------------------
// Ollama's JSON format
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    stream: bool,
    options: WireOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    keep_alive: Option<&'a str>,
    /// A JSON Schema: Ollama then only lets the model write matching JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'a Value>,
}

#[derive(Serialize)]
struct WireOptions {
    temperature: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct WireMessage {
    #[serde(default)]
    role: String,
    #[serde(default)]
    content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireToolCall {
    function: WireFunctionCall,
}

#[derive(Debug, Serialize, Deserialize)]
struct WireFunctionCall {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Serialize)]
struct WireTool<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunction<'a>,
}

impl<'a> WireTool<'a> {
    fn from_spec(spec: &'a ToolSpec) -> Self {
        Self {
            kind: "function",
            function: WireFunction {
                name: &spec.name,
                description: &spec.description,
                parameters: &spec.parameters,
            },
        }
    }
}

#[derive(Serialize)]
struct WireFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

#[derive(Deserialize)]
struct WireResponse {
    message: WireMessage,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

#[derive(Deserialize)]
struct WireError {
    error: String,
}

fn to_wire(message: &Message) -> WireMessage {
    let role = match message.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };
    WireMessage {
        role: role.to_string(),
        content: message.content.clone(),
        tool_calls: message
            .tool_calls
            .iter()
            .map(|call| WireToolCall {
                function: WireFunctionCall {
                    name: call.name.clone(),
                    // Ollama rejects anything but an object here.
                    arguments: if call.arguments.is_object() {
                        call.arguments.clone()
                    } else {
                        json!({})
                    },
                },
            })
            .collect(),
        tool_name: message.tool_name.clone(),
    }
}

fn from_wire(wire: WireMessage, tools: &[ToolSpec]) -> Message {
    let mut calls: Vec<ToolCall> = wire
        .tool_calls
        .into_iter()
        .map(|call| ToolCall {
            id: String::new(), // the agent assigns ids
            name: call.function.name,
            arguments: normalize_args(call.function.arguments),
        })
        .collect();

    let mut content = strip_think_tags(&wire.content);

    // Some models write the tool call as plain JSON text instead of using the
    // tool-calling format. If the whole reply is such a call, treat it as one.
    if calls.is_empty() {
        if let Some(call) = parse_text_tool_call(&content, tools) {
            calls.push(call);
            content.clear();
        }
    }

    Message::assistant_with_tools(content, calls)
}

/// Remove `<think>...</think>` blocks that reasoning models (Qwen3,
/// DeepSeek-R1) put before their answer.
pub(crate) fn strip_think_tags(content: &str) -> String {
    let mut rest = content;
    let mut out = String::with_capacity(content.len());
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Recognise replies like `{"name": "open_app", "arguments": {"name": "chrome"}}`,
/// optionally wrapped in ```json fences or <tool_call> tags.
fn parse_text_tool_call(content: &str, tools: &[ToolSpec]) -> Option<ToolCall> {
    let mut text = content.trim();
    for (open, close) in [
        ("<tool_call>", "</tool_call>"),
        ("```json", "```"),
        ("```", "```"),
    ] {
        if let Some(inner) = text.strip_prefix(open).and_then(|t| t.strip_suffix(close)) {
            text = inner.trim();
            break;
        }
    }
    if !text.starts_with('{') {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    let name = value.get("name")?.as_str()?;
    if !tools.iter().any(|tool| tool.name == name) {
        return None;
    }
    let arguments = value
        .get("arguments")
        .or_else(|| value.get("parameters"))
        .cloned()
        .map(normalize_args)
        .unwrap_or_else(|| json!({}));
    Some(ToolCall {
        id: String::new(),
        name: name.to_string(),
        arguments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: String::new(),
            parameters: json!({"type": "object"}),
        }
    }

    #[test]
    fn tool_results_carry_the_tool_name() {
        let call = ToolCall {
            id: "1".into(),
            name: "system_time".into(),
            arguments: json!({}),
        };
        let wire = to_wire(&Message::tool_result(&call, "12:00"));
        assert_eq!(wire.role, "tool");
        assert_eq!(wire.tool_name.as_deref(), Some("system_time"));
    }

    #[test]
    fn parses_an_ollama_tool_call_response() {
        let body = r#"{
            "model": "qwen2.5:7b",
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {"function": {"name": "open_app", "arguments": {"name": "chrome"}}}
                ]
            },
            "done": true,
            "prompt_eval_count": 120,
            "eval_count": 20
        }"#;
        let wire: WireResponse = serde_json::from_str(body).unwrap();
        assert_eq!(wire.eval_count, Some(20));
        let message = from_wire(wire.message, &[spec("open_app")]);
        assert_eq!(message.tool_calls.len(), 1);
        assert_eq!(message.tool_calls[0].name, "open_app");
        assert_eq!(message.tool_calls[0].arguments, json!({"name": "chrome"}));
    }

    #[test]
    fn accepts_arguments_sent_as_a_string() {
        let wire: WireMessage = serde_json::from_str(
            r#"{"role":"assistant","content":"","tool_calls":[
                {"function":{"name":"read_file","arguments":"{\"path\":\"a.txt\"}"}}]}"#,
        )
        .unwrap();
        let message = from_wire(wire, &[spec("read_file")]);
        assert_eq!(message.tool_calls[0].arguments, json!({"path": "a.txt"}));
    }

    #[test]
    fn understands_tool_calls_written_as_text() {
        let wire = WireMessage {
            role: "assistant".into(),
            content:
                "```json\n{\"name\": \"open_app\", \"arguments\": {\"name\": \"spotify\"}}\n```"
                    .into(),
            ..Default::default()
        };
        let message = from_wire(wire, &[spec("open_app")]);
        assert_eq!(message.tool_calls.len(), 1);
        assert!(message.content.is_empty());
    }

    #[test]
    fn ignores_json_text_for_unknown_tools() {
        let wire = WireMessage {
            role: "assistant".into(),
            content: r#"{"name": "not_a_tool"}"#.into(),
            ..Default::default()
        };
        let message = from_wire(wire, &[spec("open_app")]);
        assert!(message.tool_calls.is_empty());
    }

    #[test]
    fn strips_reasoning_blocks() {
        assert_eq!(
            strip_think_tags("<think>let me think</think>\nThe answer is 4."),
            "The answer is 4."
        );
        assert_eq!(strip_think_tags("plain answer"), "plain answer");
    }

    #[test]
    fn request_serializes_tools_in_ollama_format() {
        let tools = [spec("system_time")];
        let request = WireRequest {
            model: "m",
            messages: vec![],
            tools: tools.iter().map(WireTool::from_spec).collect(),
            stream: false,
            options: WireOptions {
                temperature: 0.2,
                num_ctx: None,
            },
            keep_alive: None,
            format: None,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert!(value.get("format").is_none(), "no schema, no format field");
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(value["tools"][0]["function"]["name"], "system_time");
        assert!(value["options"].get("num_ctx").is_none());
    }
}
