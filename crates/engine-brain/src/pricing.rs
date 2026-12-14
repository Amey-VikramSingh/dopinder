//! Claude prices, used to show what each request costs.
//!
//! Prices are US dollars per million tokens (MTok), from Anthropic's price
//! list as of November 2026. They change now and then: if a bill looks
//! different from what Dopinder reports, update this table first.
//!
//! Four kinds of token are priced separately:
//! - input: the prompt (system prompt, conversation, tool list)
//! - output: what the model writes, including its hidden thinking
//! - cache write: prompt tokens stored in the cache (1.25x input, 5-minute cache)
//! - cache read: prompt tokens served from the cache (about 0.1x input or less)

use engine_core::Usage;

/// Dollars per million tokens for one model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
}

impl Price {
    /// A 5-minute cache write costs 1.25x the input price on every model.
    pub fn cache_write(&self) -> f64 {
        self.input * 1.25
    }

    /// Dollar cost of one request's usage.
    pub fn cost(&self, usage: &Usage) -> f64 {
        let per_token = |tokens: u64, per_mtok: f64| tokens as f64 * per_mtok / 1_000_000.0;
        per_token(usage.input_tokens, self.input)
            + per_token(usage.output_tokens, self.output)
            + per_token(usage.cache_read_tokens, self.cache_read)
            + per_token(usage.cache_write_tokens, self.cache_write())
    }
}

/// The price of a Claude model, or `None` if we don't know it.
pub fn claude_price(model: &str) -> Option<Price> {
    // (input, output, cache read). Cache reads on older models are 0.1x input.
    let (input, output, cache_read) = match model {
        "claude-fable-5-2" | "claude-mythos-5-2" => (8.0, 40.0, 0.20),
        "claude-fable-5-1" | "claude-mythos-5-1" => (10.0, 50.0, 0.25),
        "claude-fable-5" | "claude-mythos-5" => (10.0, 50.0, 1.00),
        "claude-opus-5-5" => (4.0, 20.0, 0.20),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" => {
            (5.0, 25.0, 0.50)
        }
        "claude-sonnet-5-5" => (2.0, 10.0, 0.10),
        "claude-sonnet-5" => (2.0, 10.0, 0.20),
        "claude-sonnet-4-6" => (3.0, 15.0, 0.30),
        // Haiku 5.5 costs more ($0.50 / $2.50) for prompts over 100K tokens;
        // our prompts are far smaller, so we use the normal price.
        "claude-haiku-5-5" => (0.10, 0.50, 0.01),
        "claude-haiku-4-5" => (1.0, 5.0, 0.10),
        _ => return None,
    };
    Some(Price {
        input,
        output,
        cache_read,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_each_kind_of_token() {
        let price = claude_price("claude-opus-5-5").unwrap();
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_tokens: 1_000_000,
            cache_write_tokens: 1_000_000,
            cost_usd: None,
        };
        // 4 input + 20 output + 0.20 cache read + 5 cache write (1.25 x 4)
        assert!((price.cost(&usage) - 29.20).abs() < 1e-9);
    }

    #[test]
    fn small_requests_cost_fractions_of_a_cent() {
        let price = claude_price("claude-haiku-5-5").unwrap();
        let usage = Usage {
            input_tokens: 2_000,
            output_tokens: 100,
            ..Usage::default()
        };
        assert!((price.cost(&usage) - 0.00025).abs() < 1e-12);
    }

    #[test]
    fn unknown_models_have_no_price() {
        assert_eq!(claude_price("claude-imaginary-9"), None);
    }
}
