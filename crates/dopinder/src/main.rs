//! Dopinder: a personal AI agent.
//!
//! This file wires the engine together:
//!   config → brain (Ollama or Claude) → tools → agent → terminal interface.
//! The engine crates do the real work; Dopinder decides which pieces to use.

mod cli;
mod config;
mod logging;

use std::{path::PathBuf, process::ExitCode, time::Duration};

use anyhow::{Context, Result, bail};
use colored::Colorize;
use engine_brain::{ClaudeBrain, ClaudeConfig, OllamaBrain, OllamaConfig};
use engine_core::{Agent, AgentConfig, AuditLog, Brain, SafetyPolicy, ToolRegistry};
use engine_tools::{ToolSetup, web::SearchProvider};

use crate::config::Config;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{} {err:#}", "error:".red().bold());
            ExitCode::FAILURE
        }
    }
}

struct CliArgs {
    config: Option<PathBuf>,
}

/// Returns `None` when the program should just exit (after --help/--version).
fn parse_cli_args() -> Result<Option<CliArgs>> {
    let mut config = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                let path = args.next().context("--config needs a file path")?;
                config = Some(PathBuf::from(path));
            }
            "-h" | "--help" => {
                println!(
                    "Dopinder {}\n\nUsage: dopinder [--config <file>]\n\n\
                     Options:\n  -c, --config <file>  use this config file\n  \
                     -h, --help           show this help\n  -V, --version        show the version",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(None);
            }
            "-V" | "--version" => {
                println!(
                    "dopinder {} (engine {})",
                    env!("CARGO_PKG_VERSION"),
                    engine_core::ENGINE_VERSION
                );
                return Ok(None);
            }
            other => bail!("unknown option '{other}' (try --help)"),
        }
    }
    Ok(Some(CliArgs { config }))
}

async fn run() -> Result<()> {
    let Some(args) = parse_cli_args()? else {
        return Ok(());
    };
    cli::enable_colors();

    // 1. Config and folders
    let loaded = config::load(args.config.as_deref())?;
    let config = loaded.config;
    let data_dir = config.data_dir();
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("could not create the data folder {}", data_dir.display()))?;
    let _log_guard = logging::init(&data_dir.join("logs"))?;
    tracing::info!(config = %loaded.path.display(), data = %data_dir.display(), "Dopinder starting");

    // 2. Brain
    let brain = build_brain(&config)?;

    // 3. Tools
    let mut tools = ToolRegistry::new();
    let handles = engine_tools::register_all(
        &mut tools,
        ToolSetup {
            data_dir: data_dir.clone(),
            search_roots: config.tools.search_roots.clone(),
            search_provider: search_provider(&config)?,
            app_aliases: config.tools.app_aliases.clone(),
        },
    )
    .context("could not set up the tools")?;
    let unknown_tools = filter_tools(&mut tools, &config.tools.enabled);

    // 4. Show what we're running with, and check a local model is ready
    cli::print_banner(
        &config.agent.name,
        &brain.name(),
        tools.len(),
        config.safety.confirm_at,
        &loaded.path.display().to_string(),
    );
    if loaded.created {
        cli::warn(&format!(
            "created a config file for you at {}",
            loaded.path.display()
        ));
    }
    for name in unknown_tools {
        cli::warn(&format!(
            "tools.enabled lists '{name}', which doesn't exist"
        ));
    }
    if is_ollama(&config) {
        check_ollama(&ollama_brain(&config)?).await;
    }

    // 5. The agent
    let input = cli::InputLines::spawn();
    let agent_config = AgentConfig {
        name: config.agent.name.clone(),
        system_prompt: config.agent.persona.clone(),
        max_steps: config.agent.max_steps.max(1),
        max_history_messages: config.agent.max_history_messages,
        tool_timeout: Duration::from_secs(config.agent.tool_timeout_secs.max(1)),
        max_tool_output_chars: config.agent.max_tool_output_chars.max(500),
        safety: SafetyPolicy {
            confirm_at: config.safety.confirm_at,
        },
        data_dir: data_dir.clone(),
    };
    let mut agent = Agent::builder(agent_config, brain)
        .tools(tools)
        .confirmer(cli::CliConfirmer::new(input.clone()))
        .events(cli::CliEvents)
        .audit(AuditLog::to_file(data_dir.join("audit.log")))
        .build();

    // 6. Run
    cli::spawn_reminder_printer(handles.reminders);
    cli::repl(&mut agent, &input).await;
    tracing::info!("Dopinder stopped");
    Ok(())
}

/// Create the brain chosen by `brain.provider`.
fn build_brain(config: &Config) -> Result<Box<dyn Brain>> {
    match config.brain.provider.trim().to_lowercase().as_str() {
        "ollama" => Ok(Box::new(ollama_brain(config)?)),
        "claude" | "anthropic" => Ok(Box::new(claude_brain(config)?)),
        other => {
            bail!("brain.provider = \"{other}\" isn't supported. Use \"ollama\" or \"claude\".")
        }
    }
}

fn is_ollama(config: &Config) -> bool {
    config.brain.provider.trim().eq_ignore_ascii_case("ollama")
}

fn ollama_brain(config: &Config) -> Result<OllamaBrain> {
    let ollama = &config.brain.ollama;
    Ok(OllamaBrain::new(OllamaConfig {
        base_url: ollama.url.clone(),
        model: ollama.model.clone(),
        temperature: ollama.temperature,
        num_ctx: ollama.num_ctx,
        request_timeout: config.brain.request_timeout(),
        keep_alive: ollama.keep_alive.clone(),
    })?)
}

fn claude_brain(config: &Config) -> Result<ClaudeBrain> {
    let claude = &config.brain.claude;
    // The key lives in an environment variable so it never sits in a file
    // that could be shared or committed by mistake.
    let variable = &claude.api_key_env;
    let api_key = std::env::var(variable)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .with_context(|| {
            format!(
                "brain.provider is \"claude\" but the environment variable {variable} isn't set. \
                 Create a key at platform.claude.com, then run: setx {variable} \"PASTE-YOUR-KEY-HERE\" \
                 (and open a new terminal)"
            )
        })?;
    let effort = claude.effort.trim();
    Ok(ClaudeBrain::new(ClaudeConfig {
        base_url: claude.url.clone(),
        model: claude.model.clone(),
        api_key,
        max_tokens: claude.max_tokens.max(1),
        effort: (!effort.is_empty()).then(|| effort.to_string()),
        request_timeout: config.brain.request_timeout(),
    })?)
}

fn search_provider(config: &Config) -> Result<SearchProvider> {
    match config.tools.search_provider.trim().to_lowercase().as_str() {
        "duckduckgo" | "ddg" | "" => Ok(SearchProvider::DuckDuckGo),
        "brave" => {
            let variable = &config.tools.brave_api_key_env;
            let api_key = std::env::var(variable).with_context(|| {
                format!(
                    "search_provider is \"brave\" but the environment variable {variable} isn't set. \
                     Set it with: setx {variable} \"PASTE-YOUR-KEY-HERE\" (then open a new terminal)"
                )
            })?;
            Ok(SearchProvider::Brave { api_key })
        }
        other => {
            bail!("unknown tools.search_provider \"{other}\" (use \"duckduckgo\" or \"brave\")")
        }
    }
}

/// Apply `tools.enabled`. Returns names in the list that don't exist.
fn filter_tools(tools: &mut ToolRegistry, enabled: &[String]) -> Vec<String> {
    if enabled.is_empty() {
        return Vec::new();
    }
    let unknown = enabled
        .iter()
        .filter(|name| !tools.contains(name))
        .cloned()
        .collect();
    tools.retain(|name| enabled.iter().any(|wanted| wanted == name));
    unknown
}

/// Make sure Ollama is running and has the model, and say how to fix it if not.
async fn check_ollama(brain: &OllamaBrain) {
    let model = &brain.config().model;
    match brain.has_model().await {
        Ok(true) => {}
        Ok(false) => cli::warn(&format!(
            "the model '{model}' isn't downloaded yet. Run: ollama pull {model}"
        )),
        Err(err) => cli::warn(&format!("{err}")),
    }
}
