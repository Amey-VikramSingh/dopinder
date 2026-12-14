//! The terminal interface: reading input, showing what the agent does,
//! asking y/n before risky actions, and printing reminders.
//!
//! Everything here is "interface". The engine only sees the `Confirmer` and
//! `EventSink` traits, so a voice or GUI interface can replace this file
//! without touching the engine.

use std::{
    io::{self, BufRead, Write},
    sync::Arc,
};

use async_trait::async_trait;
use colored::Colorize;
use engine_core::{
    Agent, AgentError, AgentEvent, ConfirmRequest, Confirmer, EventSink, RiskLevel, UsageTotals,
};
use engine_tools::reminders::ReminderReceiver;
use tokio::sync::{Mutex, mpsc};

/// Turn on colours in older Windows terminals.
pub fn enable_colors() {
    #[cfg(windows)]
    {
        let _ = colored::control::set_virtual_terminal(true);
    }
}

/// Lines typed by the user.
///
/// A plain thread reads stdin (that's the most reliable way on Windows) and
/// sends each line into a channel. Both the main loop and the y/n confirmer
/// read from the same channel, one at a time.
#[derive(Clone)]
pub struct InputLines {
    receiver: Arc<Mutex<mpsc::UnboundedReceiver<String>>>,
}

impl InputLines {
    pub fn spawn() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(line) => {
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            receiver: Arc::new(Mutex::new(receiver)),
        }
    }

    /// The next line, or `None` when input ends (Ctrl+Z, Enter on Windows).
    pub async fn next(&self) -> Option<String> {
        self.receiver.lock().await.recv().await
    }
}

pub fn prompt() {
    print!("{} ", "you >".cyan().bold());
    let _ = io::stdout().flush();
}

/// Asks y/n in the terminal before risky actions.
pub struct CliConfirmer {
    input: InputLines,
}

impl CliConfirmer {
    pub fn new(input: InputLines) -> Self {
        Self { input }
    }
}

#[async_trait]
impl Confirmer for CliConfirmer {
    async fn confirm(&self, request: &ConfirmRequest) -> bool {
        let risk = match request.risk {
            RiskLevel::Dangerous => request.risk.to_string().red().bold(),
            _ => request.risk.to_string().yellow(),
        };
        println!(
            "  {} wants to {} ({risk})",
            "!".yellow().bold(),
            request.summary.bold()
        );
        print!("  allow? [y/N] ");
        let _ = io::stdout().flush();
        match self.input.next().await {
            Some(answer) => matches!(
                answer.trim().to_lowercase().as_str(),
                "y" | "yes" | "haan" | "ha" | "ok"
            ),
            None => false,
        }
    }
}

/// Prints a line for each step and tool call, so you can see the agent work.
pub struct CliEvents;

impl EventSink for CliEvents {
    fn emit(&self, event: AgentEvent) {
        match event {
            AgentEvent::StepStarted { step } => {
                if step == 1 {
                    println!("{}", "  thinking...".dimmed());
                } else {
                    println!("{}", format!("  thinking (step {step})...").dimmed());
                }
            }
            AgentEvent::ToolCallStarted { summary, .. } => {
                println!("  {} {}", "->".yellow(), summary.yellow());
            }
            AgentEvent::ToolCallFinished {
                name,
                success,
                preview,
            } => {
                if success {
                    println!("  {} {}", "ok".green(), name.dimmed());
                } else {
                    println!("  {} {}: {}", "x".red(), name, preview.red());
                }
            }
            AgentEvent::ToolCallDenied { name, .. } => {
                println!("  {} {}", "skipped".yellow(), name);
            }
            AgentEvent::UnknownTool { name } => {
                println!(
                    "  {} {}",
                    "?".red(),
                    format!("the model asked for a tool that doesn't exist: {name}").dimmed()
                );
            }
        }
    }
}

/// Print reminders as they fire, even while you're typing.
pub fn spawn_reminder_printer(mut reminders: ReminderReceiver) {
    tokio::spawn(async move {
        while let Some(reminder) = reminders.recv().await {
            // \x07 rings the terminal bell.
            println!(
                "\n\x07{} {}\n",
                "[Reminder]".magenta().bold(),
                reminder.message.bold()
            );
            prompt();
        }
    });
}

pub fn print_banner(
    name: &str,
    brain: &str,
    tool_count: usize,
    confirm_at: RiskLevel,
    config: &str,
) {
    println!();
    println!(
        "  {}  {}",
        name.magenta().bold(),
        format!(
            "v{} (engine v{})",
            env!("CARGO_PKG_VERSION"),
            engine_core::ENGINE_VERSION
        )
        .dimmed()
    );
    println!(
        "  {} {}   {} {}   {} {}+",
        "brain:".dimmed(),
        brain,
        "tools:".dimmed(),
        tool_count,
        "confirm:".dimmed(),
        confirm_at
    );
    println!("  {} {}", "config:".dimmed(), config.dimmed());
    println!(
        "  {}",
        "Type a request, /help for commands, /exit to quit.".dimmed()
    );
    println!();
}

pub fn warn(message: &str) {
    println!("  {} {}", "warning:".yellow().bold(), message);
}

fn print_help() {
    println!(
        "\
  Commands:
    /help      show this help
    /tools     list the tools Dopinder can use
    /clear     forget this conversation (notes are kept)
    /history   show how many messages are in memory
    /model     show which model is answering
    /usage     show tokens used and money spent this session
    /exit      quit (Ctrl+C also works)

  Try:
    what's the time?
    open spotify
    find my resume and open it
    search the latest Rust release and summarise it
    note: buy milk         then: what's in my notes?
    remind me in 20 minutes to call mom"
    );
}

enum Flow {
    Continue,
    Exit,
}

fn handle_command(command: &str, agent: &mut Agent) -> Flow {
    match command.trim().to_lowercase().as_str() {
        "help" | "h" | "?" => print_help(),
        "tools" => {
            println!("  {} tools:", agent.tools().len());
            for tool in agent.tools().iter() {
                let first_sentence = tool
                    .description()
                    .split(". ")
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches('.');
                println!("    {:<16} {}", tool.name().cyan(), first_sentence.dimmed());
            }
        }
        "clear" | "reset" => {
            agent.clear_history();
            println!("  {}", "Conversation cleared.".dimmed());
        }
        "history" => println!("  {} messages in memory.", agent.history().len()),
        "model" | "brain" => println!("  {}", agent.brain_name()),
        "usage" | "cost" => {
            let usage = agent.session_usage();
            if usage.calls == 0 {
                println!("  {}", "Nothing used yet.".dimmed());
            } else {
                println!("  This session: {}", describe_usage(usage));
            }
        }
        "exit" | "quit" | "q" | "bye" => return Flow::Exit,
        other => println!("  Unknown command '/{other}'. Type /help."),
    }
    Flow::Continue
}

/// The main read → think → answer loop.
pub async fn repl(agent: &mut Agent, input: &InputLines) {
    let name = agent.config().name.clone();
    loop {
        prompt();
        let Some(line) = input.next().await else {
            println!();
            break;
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(command) = line.strip_prefix('/') {
            match handle_command(command, agent) {
                Flow::Continue => continue,
                Flow::Exit => break,
            }
        }

        match agent.run_turn(line).await {
            Ok(answer) => {
                println!();
                println!("{} {}", format!("{name} >").magenta().bold(), answer.trim());
                // Show the price of turns that cost money (cloud models only).
                let usage = agent.last_turn_usage();
                if usage.cost_usd > 0.0 {
                    println!("  {}", describe_usage(usage).dimmed());
                }
                println!();
            }
            Err(AgentError::MaxStepsReached(steps)) => {
                println!(
                    "  {} I took {steps} steps without finishing. Try asking in smaller parts.",
                    "!".yellow().bold()
                );
            }
            Err(err) => {
                println!("  {} {err}", "error:".red().bold());
            }
        }
    }
    println!("  {}", "Bye!".dimmed());
}

/// One line like `$0.0123 · 2 calls · 12,345 tokens in (10,000 cached) · 210 out`.
fn describe_usage(usage: &UsageTotals) -> String {
    let mut parts = Vec::new();
    let cost = format!("${:.4}", usage.cost_usd);
    parts.push(if usage.unpriced_calls > 0 && usage.cost_usd > 0.0 {
        format!("at least {cost}")
    } else if usage.unpriced_calls > 0 {
        "cost unknown".to_string()
    } else if usage.cost_usd == 0.0 {
        "free (local model)".to_string()
    } else {
        cost
    });
    let calls = usage.calls;
    parts.push(format!("{calls} call{}", if calls == 1 { "" } else { "s" }));
    let prompt_tokens = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
    let mut tokens_in = format!("{} tokens in", thousands(prompt_tokens));
    if usage.cache_read_tokens > 0 {
        tokens_in.push_str(&format!(" ({} cached)", thousands(usage.cache_read_tokens)));
    }
    parts.push(tokens_in);
    parts.push(format!("{} out", thousands(usage.output_tokens)));
    parts.join(" · ")
}

/// 1234567 -> "1,234,567".
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_get_thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn usage_line_shows_cost_calls_and_cache() {
        let usage = UsageTotals {
            calls: 2,
            input_tokens: 2_000,
            output_tokens: 150,
            cache_read_tokens: 10_000,
            cache_write_tokens: 0,
            cost_usd: 0.0123,
            unpriced_calls: 0,
        };
        assert_eq!(
            describe_usage(&usage),
            "$0.0123 · 2 calls · 12,000 tokens in (10,000 cached) · 150 out"
        );
    }

    #[test]
    fn unknown_prices_are_flagged() {
        let usage = UsageTotals {
            calls: 1,
            unpriced_calls: 1,
            ..UsageTotals::default()
        };
        assert!(describe_usage(&usage).starts_with("cost unknown"));
    }
}
