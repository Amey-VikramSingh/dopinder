//! Picking the model that writes the paper, from a `provider:model` spec
//! like `gemini:gemini-3.5-flash` or `ollama:qwen2.5:7b`.
//!
//! Several specs separated by commas make a fallback chain: the first model
//! is asked, and if it fails (overloaded, retired...) the next one is.
//! `gemini:gemini-3.5-flash,gemini:gemini-3.5-flash-lite`

use anyhow::Result;
use engine_brain::{
    OpenAiCompatBrain, Provider, SpecOptions,
    spec::{self, has_key},
};
use engine_core::Brain;
use serde::Serialize;

pub use engine_brain::spec::{LOCAL_DEFAULT, split_spec};

/// A spec (or a comma-separated fallback chain of specs) -> a ready brain.
pub fn build_brain(spec: &str) -> Result<Box<dyn Brain>> {
    let options = SpecOptions {
        // A paper in Devanagari is long in tokens; give local models room.
        ollama_num_ctx: 16_384,
        ollama_timeout: std::time::Duration::from_secs(900),
        ..SpecOptions::default()
    };
    Ok(spec::build_brain_with(spec, &options)?)
}

pub fn hosted_brain(provider: Provider, model: &str) -> Result<OpenAiCompatBrain> {
    Ok(spec::hosted_brain(provider, model)?)
}

/// One choice in the demo page's model menu.
#[derive(Debug, Clone, Serialize)]
pub struct BrainChoice {
    pub spec: &'static str,
    pub label: &'static str,
    /// False when its API key isn't saved on this PC.
    pub available: bool,
}

/// The models the demo page offers, best first. Hosted ones only show as
/// available when their key is saved.
pub fn demo_choices() -> Vec<BrainChoice> {
    vec![
        BrainChoice {
            // Flash is better; Flash-Lite steps in when Flash is overloaded,
            // which happens often on the free tier.
            spec: "gemini:gemini-3.5-flash,gemini:gemini-3.5-flash-lite",
            label: "Gemini 3.5 Flash (free tier; Flash-Lite when busy)",
            available: has_key("GEMINI_API_KEY"),
        },
        BrainChoice {
            spec: "claude:claude-sonnet-5-5",
            label: "Claude Sonnet 5.5 (paid)",
            available: has_key("ANTHROPIC_API_KEY"),
        },
        BrainChoice {
            spec: LOCAL_DEFAULT,
            label: "Local qwen2.5:7b (free, slow, weak)",
            available: true,
        },
    ]
}

/// The best model that's ready to use: the first available demo choice.
pub fn best_available() -> &'static str {
    demo_choices()
        .into_iter()
        .find(|choice| choice.available)
        .map(|choice| choice.spec)
        .unwrap_or(LOCAL_DEFAULT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brain_specs_split_on_the_first_colon_only() {
        assert_eq!(split_spec("ollama:qwen2.5:7b"), ("ollama", "qwen2.5:7b"));
        assert_eq!(split_spec("groq"), ("groq", ""));
        assert_eq!(split_spec("gemini:"), ("gemini", ""));
    }

    #[test]
    fn a_model_is_required() {
        assert!(build_brain("groq").is_err());
    }

    #[test]
    fn unknown_providers_are_named() {
        let err = build_brain("mystery:x").err().unwrap().to_string();
        assert!(err.contains("mystery"));
    }

    #[test]
    fn a_comma_list_makes_a_fallback_chain() {
        // Two local models: needs no keys, and building a brain doesn't
        // contact Ollama, so this works without it running.
        let brain = build_brain("ollama:qwen2.5:7b, ollama:qwen2.5:3b").unwrap();
        assert_eq!(brain.name(), "ollama/qwen2.5:7b", "the first one leads");
        // A bad entry anywhere in the chain is reported up front.
        let err = build_brain("ollama:qwen2.5:7b,mystery:x")
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("mystery"));
        assert!(build_brain(" , ").is_err());
    }

    #[test]
    fn the_local_model_is_always_offered() {
        let choices = demo_choices();
        let local = choices.iter().find(|c| c.spec == LOCAL_DEFAULT).unwrap();
        assert!(local.available);
    }
}
