//! # engine-brain
//!
//! Implementations of [`engine_core::Brain`] for real language models.
//!
//! - [`OllamaBrain`]: local models through Ollama (free, offline).
//! - [`ClaudeBrain`]: Anthropic's Claude models over the internet.
//! - [`FallbackBrain`]: tries several brains in order (for overloaded models).
//! - [`OpenAiCompatBrain`]: any service with an OpenAI-style API (Groq,
//!   Gemini, OpenRouter, Together...), mostly hosting open models.
//!
//! Each provider is one struct that implements `Brain`. Nothing else in the
//! engine changes when one is added.

pub mod claude;
pub mod fallback;
mod http;
pub mod ollama;
pub mod openai_compat;
pub mod pricing;
pub mod spec;

pub use claude::{ClaudeBrain, ClaudeConfig};
pub use fallback::FallbackBrain;
pub use http::is_placeholder_key;
pub use ollama::{OllamaBrain, OllamaConfig};
pub use openai_compat::{OpenAiCompatBrain, OpenAiCompatConfig, Provider};
pub use spec::{SpecOptions, build_brain, build_brain_with, check_spec, split_spec};
