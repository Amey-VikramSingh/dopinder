//! The `Brain` trait: anything that can take a conversation and reply.
//!
//! The agent loop only ever talks to `dyn Brain`, so swapping Ollama for
//! Claude or OpenAI means writing one new `impl Brain`, nothing else.

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::{error::BrainError, message::Message};

/// Describes a tool to the model: its name, what it does, and a JSON Schema
/// for its arguments. Built from [`crate::Tool::spec`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// What the agent sends to the brain on each step.
#[derive(Debug, Clone, Copy)]
pub struct ChatRequest<'a> {
    /// The full conversation, system prompt first.
    pub messages: &'a [Message],
    /// The tools the model may call.
    pub tools: &'a [ToolSpec],
    /// A JSON Schema the reply must follow, or `None` for normal text.
    /// Brains pass it to the provider, which then only produces matching
    /// JSON. Usually reached through [`crate::structured::ask_structured`].
    pub output_schema: Option<&'a Value>,
}

/// What one brain call used, when the provider reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Prompt tokens billed at the normal input price.
    pub input_tokens: u64,
    /// Tokens the model wrote (including any hidden thinking).
    pub output_tokens: u64,
    /// Prompt tokens served from the provider's prompt cache (much cheaper).
    pub cache_read_tokens: u64,
    /// Prompt tokens written into the cache this call (slightly dearer).
    pub cache_write_tokens: u64,
    /// What the call cost in US dollars. `None` when the brain doesn't know
    /// the price (e.g. an unknown model); `Some(0.0)` for local models.
    pub cost_usd: Option<f64>,
}

/// Running totals over many brain calls, e.g. one turn or a whole session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UsageTotals {
    /// Brain calls counted.
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Sum of the known costs.
    pub cost_usd: f64,
    /// Calls whose cost was unknown, so `cost_usd` is a lower bound if > 0.
    pub unpriced_calls: u64,
}

impl UsageTotals {
    /// Add one call. `None` means the provider reported nothing at all.
    pub fn add(&mut self, usage: Option<&Usage>) {
        self.calls += 1;
        let Some(usage) = usage else {
            self.unpriced_calls += 1;
            return;
        };
        self.input_tokens += usage.input_tokens;
        self.output_tokens += usage.output_tokens;
        self.cache_read_tokens += usage.cache_read_tokens;
        self.cache_write_tokens += usage.cache_write_tokens;
        match usage.cost_usd {
            Some(cost) => self.cost_usd += cost,
            None => self.unpriced_calls += 1,
        }
    }

    /// Add another set of totals (e.g. a helper agent's) to these.
    pub fn merge(&mut self, other: &UsageTotals) {
        self.calls += other.calls;
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.cost_usd += other.cost_usd;
        self.unpriced_calls += other.unpriced_calls;
    }
}

/// What the brain sends back.
#[derive(Debug, Clone)]
pub struct ChatResponse {
    /// An assistant message: text, tool calls, or both.
    pub message: Message,
    pub usage: Option<Usage>,
}

/// A language model.
///
/// `#[async_trait]` lets a trait have `async fn` *and* still be used as
/// `Box<dyn Brain>`. (Plain `async fn` in traits can't be used with `dyn` yet.)
#[async_trait]
pub trait Brain: Send + Sync {
    /// A short label like `"ollama/qwen2.5:7b"`, for logs and the UI.
    fn name(&self) -> String;

    /// Send the conversation and get the model's next message.
    async fn chat(&self, request: ChatRequest<'_>) -> Result<ChatResponse, BrainError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_add_up_tokens_and_known_costs() {
        let mut totals = UsageTotals::default();
        let call = Usage {
            input_tokens: 100,
            output_tokens: 10,
            cache_read_tokens: 1_000,
            cache_write_tokens: 50,
            cost_usd: Some(0.01),
        };
        totals.add(Some(&call));
        totals.add(Some(&call));
        assert_eq!(totals.calls, 2);
        assert_eq!(totals.input_tokens, 200);
        assert_eq!(totals.cache_read_tokens, 2_000);
        assert!((totals.cost_usd - 0.02).abs() < 1e-12);
        assert_eq!(totals.unpriced_calls, 0);
    }

    #[test]
    fn calls_without_a_price_are_counted_separately() {
        let mut totals = UsageTotals::default();
        totals.add(None);
        totals.add(Some(&Usage {
            output_tokens: 5,
            ..Usage::default()
        }));
        assert_eq!(totals.calls, 2);
        assert_eq!(totals.unpriced_calls, 2);
        assert_eq!(totals.output_tokens, 5);
    }
}
