//! Building a brain from a text spec, so any app or config file can name a
//! model the same way: `provider:model`.
//!
//! ```text
//! ollama:qwen2.5:7b
//! gemini:gemini-3.5-flash
//! claude:claude-sonnet-5-5
//! gemini:gemini-3.5-flash,gemini:gemini-3.5-flash-lite   (fallback chain)
//! ```
//!
//! Several specs separated by commas make a [`FallbackBrain`]: the first is
//! asked, and if it fails the next one is.
//!
//! API keys come from environment variables (never from config files). On
//! Windows, a key saved with `setx` is also read straight from the registry,
//! so it works even in a terminal opened before it was saved.

use std::time::Duration;

use engine_core::{Brain, BrainError};

use crate::{
    ClaudeBrain, ClaudeConfig, FallbackBrain, OllamaBrain, OllamaConfig, OpenAiCompatBrain,
    OpenAiCompatConfig, Provider,
};

/// The free local model, used when nothing else is chosen.
pub const LOCAL_DEFAULT: &str = "ollama:qwen2.5:7b";

/// Settings that apply to every brain built from a spec.
#[derive(Debug, Clone)]
pub struct SpecOptions {
    /// Context window for local Ollama models.
    pub ollama_num_ctx: u32,
    /// How long one local request may take.
    pub ollama_timeout: Duration,
    /// 0 = focused and repeatable, 1 = creative.
    pub temperature: f32,
}

impl Default for SpecOptions {
    fn default() -> Self {
        Self {
            ollama_num_ctx: 8_192,
            ollama_timeout: Duration::from_secs(300),
            temperature: 0.2,
        }
    }
}

/// `"groq:some-model"` -> `("groq", "some-model")`. Only the first `:`
/// separates, because Ollama model names contain one too (`qwen2.5:7b`).
pub fn split_spec(spec: &str) -> (&str, &str) {
    let (provider, model) = spec.split_once(':').unwrap_or((spec, ""));
    (provider.trim(), model.trim())
}

/// A spec (or a comma-separated fallback chain of specs) -> a ready brain,
/// with default options.
pub fn build_brain(spec: &str) -> Result<Box<dyn Brain>, BrainError> {
    build_brain_with(spec, &SpecOptions::default())
}

/// Like [`build_brain`], with explicit options.
pub fn build_brain_with(spec: &str, options: &SpecOptions) -> Result<Box<dyn Brain>, BrainError> {
    let specs: Vec<&str> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    match specs.as_slice() {
        [] => Err(BrainError::Setup(
            "a model is needed, like gemini:gemini-3.5-flash or ollama:qwen2.5:7b".to_string(),
        )),
        [single] => build_one(single, true, options),
        chain => {
            // Only the last brain retries: for the others, moving on to the
            // backup beats waiting for an overloaded model to recover.
            let last = chain.len() - 1;
            let brains = chain
                .iter()
                .enumerate()
                .map(|(index, spec)| build_one(spec, index == last, options))
                .collect::<Result<Vec<_>, _>>()?;
            let brain = FallbackBrain::new(brains)
                .ok_or_else(|| BrainError::Setup("an empty model list".to_string()))?;
            Ok(Box::new(brain))
        }
    }
}

/// Check a spec without needing API keys: right shape, known providers.
/// Useful for validating config files on a machine without the keys.
pub fn check_spec(spec: &str) -> Result<(), BrainError> {
    let specs: Vec<&str> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if specs.is_empty() {
        return Err(BrainError::Setup("an empty model spec".to_string()));
    }
    for single in specs {
        let (provider, model) = split_spec(single);
        if model.is_empty() {
            return Err(BrainError::Setup(format!(
                "'{single}' needs a model too, like {provider}:MODEL-NAME"
            )));
        }
        if Provider::from_name(provider).is_none() && !matches!(provider, "ollama" | "claude") {
            return Err(unknown_provider(provider));
        }
    }
    Ok(())
}

/// One `provider:model` spec -> a brain. `retry` says whether a hosted
/// brain should retry busy servers itself (no when a backup is next).
fn build_one(spec: &str, retry: bool, options: &SpecOptions) -> Result<Box<dyn Brain>, BrainError> {
    let (provider, model) = split_spec(spec);
    if model.is_empty() {
        return Err(BrainError::Setup(format!(
            "'{spec}' needs a model too, like ollama:qwen2.5:7b or groq:MODEL-NAME"
        )));
    }
    if let Some(hosted) = Provider::from_name(provider) {
        let key = api_key(hosted.api_key_env(), hosted.key_page())?;
        let mut config = OpenAiCompatConfig::for_provider(hosted, key, model);
        if !retry {
            config.max_retries = 0;
        }
        return Ok(Box::new(OpenAiCompatBrain::new(config)?));
    }
    match provider {
        "ollama" => Ok(Box::new(OllamaBrain::new(OllamaConfig {
            model: model.to_string(),
            temperature: options.temperature,
            num_ctx: Some(options.ollama_num_ctx),
            request_timeout: options.ollama_timeout,
            ..OllamaConfig::default()
        })?)),
        "claude" => Ok(Box::new(ClaudeBrain::new(ClaudeConfig {
            model: model.to_string(),
            api_key: api_key("ANTHROPIC_API_KEY", "platform.claude.com")?,
            ..ClaudeConfig::default()
        })?)),
        other => Err(unknown_provider(other)),
    }
}

fn unknown_provider(name: &str) -> BrainError {
    BrainError::Setup(format!(
        "unknown provider '{name}'. Use ollama, groq, gemini, openrouter, together or claude"
    ))
}

/// A brain for a hosted provider, e.g. to list its models.
pub fn hosted_brain(provider: Provider, model: &str) -> Result<OpenAiCompatBrain, BrainError> {
    let key = api_key(provider.api_key_env(), provider.key_page())?;
    OpenAiCompatBrain::new(OpenAiCompatConfig::for_provider(provider, key, model))
}

/// True when a usable (non-placeholder) key is saved in `variable`.
pub fn has_key(variable: &str) -> bool {
    read_key(variable).is_some_and(|key| !crate::is_placeholder_key(&key))
}

/// Read an API key, with a helpful message when it's missing.
fn api_key(variable: &str, key_page: &str) -> Result<String, BrainError> {
    read_key(variable).ok_or_else(|| {
        BrainError::Setup(format!(
            "no API key found in {variable}. Create one at {key_page}, then run: \
             setx {variable} \"PASTE-YOUR-KEY-HERE\" (replacing PASTE-YOUR-KEY-HERE \
             with the real key)"
        ))
    })
}

/// A key from the environment, or else from the user's saved settings.
pub fn read_key(variable: &str) -> Option<String> {
    std::env::var(variable)
        .ok()
        .or_else(|| saved_user_variable(variable))
        .filter(|key| !key.trim().is_empty())
}

/// A user environment variable as saved in the registry (Windows only).
fn saved_user_variable(variable: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    // Output looks like:  "    GROQ_API_KEY    REG_SZ    gsk_..."
    let output = std::process::Command::new("reg")
        .args(["query", r"HKCU\Environment", "/v", variable])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with(variable))?;
    let (_, value) = line.split_once("REG_SZ")?;
    Some(value.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_split_on_the_first_colon_only() {
        assert_eq!(split_spec("ollama:qwen2.5:7b"), ("ollama", "qwen2.5:7b"));
        assert_eq!(split_spec("groq"), ("groq", ""));
        assert_eq!(split_spec("gemini:"), ("gemini", ""));
    }

    #[test]
    fn a_model_is_required() {
        assert!(build_brain("groq").is_err());
        assert!(check_spec("groq").is_err());
    }

    #[test]
    fn unknown_providers_are_named() {
        let err = build_brain("mystery:x").err().unwrap().to_string();
        assert!(err.contains("mystery"));
        assert!(
            check_spec("mystery:x")
                .unwrap_err()
                .to_string()
                .contains("mystery")
        );
    }

    #[test]
    fn checking_needs_no_keys() {
        check_spec("gemini:gemini-3.5-flash, claude:claude-sonnet-5-5").unwrap();
        check_spec("ollama:qwen2.5:7b").unwrap();
        assert!(check_spec(" , ").is_err());
    }

    #[test]
    fn a_comma_list_makes_a_fallback_chain() {
        // Building a local brain doesn't contact Ollama.
        let brain = build_brain("ollama:qwen2.5:7b, ollama:qwen2.5:3b").unwrap();
        assert_eq!(brain.name(), "ollama/qwen2.5:7b", "the first one leads");
        assert!(build_brain("ollama:qwen2.5:7b,mystery:x").is_err());
        assert!(build_brain(" , ").is_err());
    }
}
