//! `agentkit`: build and run client agents from a project folder.
//!
//! ```text
//! agentkit new my-client                 copy the starter project
//! agentkit check                         find mistakes in the files
//! agentkit list                          agents, workflows, knowledge
//! agentkit ask desk "fees for NEET?"     one request to an agent
//! agentkit chat desk                     talk to an agent
//! agentkit run enquiry message="..."     run a workflow
//! agentkit runs                          recent runs
//! agentkit show RUN-ID                   one run, step by step
//! agentkit approve RUN-ID [--reject] [--note "..."]
//! agentkit serve [--port 8090] [--telegram desk]   API + chat page (+ bot)
//! ```
//!
//! Commands work on the current folder; `--project DIR` picks another.

mod starter;
mod usage;

use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use colored::Colorize;
use engine_core::{AgentEvent, ConfirmRequest, Confirmer, EventSink, UsageTotals};
use engine_flow::{FlowObserver, Kit, Project, RunRecord, RunStatus, StepOutcome};
use serde_json::{Map, Value};

const HELP: &str = "\
agentkit: build and run client agents from a project folder

USAGE
  agentkit new FOLDER [--template NAME]   start a project (templates: front-desk, coding-coach)
  agentkit check                          find mistakes in the project files
  agentkit list                           show agents, workflows and knowledge
  agentkit ask AGENT \"REQUEST\"            one request to an agent
  agentkit chat AGENT                     talk to an agent (empty line quits)
  agentkit run WORKFLOW name=value ...    run a workflow
  agentkit runs                           recent workflow runs
  agentkit show RUN-ID                    one run, step by step
  agentkit approve RUN-ID [--reject] [--note TEXT]
  agentkit serve                          HTTP API + chat page at http://localhost:8090

OPTIONS
  --project DIR    the project folder (default: the current folder)
  --verbose        show engine logs
  --port N         serve: port (default 8090)
  --host ADDR      serve: address to listen on (default 127.0.0.1, this computer only;
                   anything else needs AGENTKIT_TOKEN set)
  --telegram AGENT serve: also answer Telegram messages with AGENT
                   (bot token from @BotFather in TELEGRAM_BOT_TOKEN)
  --telegram-token-var NAME    serve: read the bot token from NAME instead
  --telegram-allowed-var NAME  serve: read the allowed chat ids from NAME instead
                   (default TELEGRAM_ALLOWED_CHATS; empty = anyone)
  --public-chat    serve: anyone may chat (for a public demo page); workflows
                   and approvals still need AGENTKIT_TOKEN, and are off without it
  --publish-usage URL  serve: every 6 hours, push user counts (counts only) to the
                   'usage' branch of this GitHub repo, for README badges

Schedules (schedules/*.toml in a project) run while serve is running; their
messages go to Telegram when --telegram is on, else to this terminal.

SECRETS (environment variables, saved with setx on Windows)
  GEMINI_API_KEY / ANTHROPIC_API_KEY / ...   model keys
  AGENTKIT_TOKEN       when set, API calls need: Authorization: Bearer <token>
  TELEGRAM_BOT_TOKEN   for --telegram
  TELEGRAM_ALLOWED_CHATS  comma-separated chat ids allowed to use the bot
  GITHUB_TOKEN         optional, read-only: more GitHub requests per hour
";

#[tokio::main]
async fn main() {
    if let Err(err) = real_main().await {
        eprintln!("{} {err:#}", "error:".red().bold());
        std::process::exit(1);
    }
}

async fn real_main() -> Result<()> {
    let mut args = Args::parse(std::env::args().skip(1).collect())?;
    // Warnings (e.g. a Telegram message that couldn't be sent) always show;
    // --verbose shows everything the engine does.
    tracing_subscriber::fmt()
        .with_env_filter(if args.verbose { "info" } else { "warn" })
        .with_writer(io::stderr)
        .without_time()
        .init();
    let Some(command) = args.next() else {
        print!("{HELP}");
        return Ok(());
    };
    match command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(())
        }
        "new" => {
            let folder = args
                .next()
                .context("which folder? e.g. agentkit new my-client")?;
            starter::write(&args.template, &PathBuf::from(&folder))?;
            println!("{} {folder}", "created".green().bold());
            println!("next: edit its files, then  agentkit check --project {folder}");
            Ok(())
        }
        "check" => check(&args),
        "list" => list(&args),
        "ask" => {
            let agent = args
                .next()
                .context("which agent? e.g. agentkit ask desk \"hi\"")?;
            let request = args.rest().join(" ");
            if request.trim().is_empty() {
                bail!("what should {agent} do? e.g. agentkit ask {agent} \"NEET fees?\"");
            }
            let kit = load(&args, true)?;
            let (answer, usage) = kit.ask(&agent, &request).await?;
            println!("\n{}\n", answer);
            print_usage(&usage);
            Ok(())
        }
        "chat" => {
            let agent = args
                .next()
                .context("which agent? e.g. agentkit chat desk")?;
            chat(&args, &agent).await
        }
        "run" => {
            let workflow = args
                .next()
                .context("which workflow? e.g. agentkit run enquiry message=\"...\"")?;
            let inputs = parse_inputs(&args.rest())?;
            let kit = load(&args, false)?;
            let run = kit.start(&workflow, inputs).await?;
            print_run(&run, false);
            exit_status(&run)
        }
        "runs" => {
            let kit = load(&args, false)?;
            let runs = kit.store().list()?;
            if runs.is_empty() {
                println!("no runs yet");
            }
            for run in runs.iter().take(30) {
                println!(
                    "{}  {:<16} {}",
                    run.id,
                    run.workflow,
                    status_text(&run.status)
                );
            }
            Ok(())
        }
        "show" => {
            let id = args.next().context("which run? see: agentkit runs")?;
            let kit = load(&args, false)?;
            print_run(&kit.store().load(&id)?, true);
            Ok(())
        }
        "approve" => {
            let id = args.next().context("which run? see: agentkit runs")?;
            let kit = load(&args, false)?;
            let run = kit.approve(&id, !args.reject, &args.note).await?;
            print_run(&run, false);
            exit_status(&run)
        }
        "serve" => serve(&args).await,
        other => bail!("unknown command '{other}'. Run agentkit help"),
    }
}

/// A failed run is an error for scripts calling agentkit.
fn exit_status(run: &RunRecord) -> Result<()> {
    match &run.status {
        RunStatus::Failed { .. } => bail!("the run failed"),
        _ => Ok(()),
    }
}

/// Command-line arguments: positional words plus a few flags.
struct Args {
    words: Vec<String>,
    position: usize,
    project: PathBuf,
    verbose: bool,
    reject: bool,
    note: String,
    port: u16,
    host: String,
    telegram: Option<String>,
    telegram_token_var: String,
    telegram_allowed_var: String,
    template: String,
    publish_usage: Option<String>,
    public_chat: bool,
}

impl Args {
    fn parse(raw: Vec<String>) -> Result<Self> {
        let mut args = Args {
            words: Vec::new(),
            position: 0,
            project: PathBuf::from("."),
            verbose: false,
            reject: false,
            note: String::new(),
            port: 8090,
            host: "127.0.0.1".to_string(),
            telegram: None,
            telegram_token_var: "TELEGRAM_BOT_TOKEN".to_string(),
            telegram_allowed_var: "TELEGRAM_ALLOWED_CHATS".to_string(),
            template: starter::DEFAULT_TEMPLATE.to_string(),
            publish_usage: None,
            public_chat: false,
        };
        let mut raw = raw.into_iter();
        while let Some(word) = raw.next() {
            match word.as_str() {
                "--project" | "-p" => {
                    args.project = raw.next().context("--project needs a folder")?.into();
                }
                "--verbose" | "-v" => args.verbose = true,
                "--reject" => args.reject = true,
                "--note" => args.note = raw.next().context("--note needs text")?,
                "--port" => {
                    args.port = raw
                        .next()
                        .context("--port needs a number")?
                        .parse()
                        .context("--port needs a number like 8090")?;
                }
                "--host" => args.host = raw.next().context("--host needs an address")?,
                "--telegram-token-var" => {
                    args.telegram_token_var =
                        raw.next().context("--telegram-token-var needs a name")?;
                }
                "--telegram-allowed-var" => {
                    args.telegram_allowed_var =
                        raw.next().context("--telegram-allowed-var needs a name")?;
                }
                "--public-chat" => args.public_chat = true,
                "--publish-usage" => {
                    args.publish_usage = Some(
                        raw.next()
                            .context("--publish-usage needs a GitHub repo URL")?,
                    );
                }
                "--template" | "-t" => {
                    args.template = raw.next().context("--template needs a name")?;
                }
                "--telegram" => {
                    args.telegram = Some(raw.next().context("--telegram needs an agent name")?);
                }
                _ => args.words.push(word),
            }
        }
        Ok(args)
    }

    fn next(&mut self) -> Option<String> {
        let word = self.words.get(self.position).cloned();
        self.position += 1;
        word
    }

    fn rest(&self) -> Vec<String> {
        self.words.get(self.position..).unwrap_or_default().to_vec()
    }
}

/// `name=value` pairs -> workflow inputs.
fn parse_inputs(pairs: &[String]) -> Result<Map<String, Value>> {
    let mut inputs = Map::new();
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .with_context(|| format!("'{pair}' should look like name=value"))?;
        inputs.insert(name.trim().to_string(), Value::String(value.to_string()));
    }
    Ok(inputs)
}

/// Every tool the app offers. Agents still only get the ones they list.
fn build_kit(project: Project, interactive: bool) -> Result<Kit> {
    let http = engine_tools::web::http_client().context("could not set up web access")?;
    let builder = Kit::builder(project)
        .tool(engine_tools::system::SystemTimeTool)
        .tool(engine_tools::web::WebSearchTool::new(
            http.clone(),
            engine_tools::web::SearchProvider::DuckDuckGo,
        ))
        .tool(engine_tools::web::ReadWebpageTool::new(http.clone()));
    // Read-only coding-site tools (used by the coding coach).
    let leetcode = engine_tools::leetcode::LeetCode::new(http.clone());
    let (pick, problem, daily) = leetcode.tools();
    let github =
        engine_tools::github::GitHub::new(http, engine_brain::spec::read_key("GITHUB_TOKEN"));
    let (find_issues, issue) = github.tools();
    let mut builder = builder
        .tool(pick)
        .tool(problem)
        .tool(daily)
        .tool(find_issues)
        .tool(issue)
        .events(PrintEvents)
        .observer(PrintSteps);
    if interactive {
        builder = builder.confirmer(AskInTerminal);
    }
    Ok(builder.build())
}

fn load(args: &Args, interactive: bool) -> Result<Kit> {
    let project = Project::load(&args.project).with_context(|| {
        format!(
            "could not load the project in '{}' (start one with: agentkit new FOLDER)",
            args.project.display()
        )
    })?;
    let kit = build_kit(project, interactive)?;
    let problems = kit.check();
    if !problems.is_empty() {
        for problem in &problems {
            eprintln!("  {} {problem}", "x".red());
        }
        bail!("fix the problems above first (agentkit check lists them)");
    }
    Ok(kit)
}

fn check(args: &Args) -> Result<()> {
    let project = Project::load(&args.project)?;
    let kit = build_kit(project, false)?;
    let problems = kit.check();
    if problems.is_empty() {
        let project = kit.project();
        println!(
            "{} {}: {} agents, {} workflows, {} knowledge sections",
            "ok".green().bold(),
            project.info.name,
            project.agents.len(),
            project.workflows.len(),
            project.knowledge.len()
        );
        return Ok(());
    }
    for problem in &problems {
        println!("  {} {problem}", "x".red());
    }
    bail!("{} problem(s) found", problems.len())
}

fn list(args: &Args) -> Result<()> {
    let project = Project::load(&args.project)?;
    println!(
        "{}  (model: {})",
        project.info.name.bold(),
        project.info.brain
    );
    if !project.info.description.is_empty() {
        println!("{}", project.info.description.dimmed());
    }
    println!("\n{}", "agents".bold());
    for agent in project.agents.values() {
        let mut uses: Vec<String> = agent.tools.clone();
        if agent.knowledge {
            uses.push("knowledge".into());
        }
        uses.extend(agent.agents.iter().map(|a| format!("ask_{a}")));
        println!("  {:<14} {}", agent.name.cyan(), agent.description);
        if !uses.is_empty() {
            println!(
                "  {:<14} {}",
                "",
                format!("uses: {}", uses.join(", ")).dimmed()
            );
        }
    }
    println!("\n{}", "workflows".bold());
    for workflow in project.workflows.values() {
        let inputs: Vec<&str> = workflow.inputs.iter().map(|i| i.name.as_str()).collect();
        println!(
            "  {:<14} {} {}",
            workflow.name.cyan(),
            workflow.description,
            if inputs.is_empty() {
                "(no inputs)".dimmed().to_string()
            } else {
                format!("(inputs: {})", inputs.join(", "))
                    .dimmed()
                    .to_string()
            }
        );
    }
    if !project.schedules.is_empty() {
        println!("\n{}", "schedules".bold());
        for schedule in project.schedules.values() {
            let days = if schedule.days.is_empty() {
                "every day".to_string()
            } else {
                schedule.days.join(", ")
            };
            println!(
                "  {:<14} {} at {} ({days})",
                schedule.name.cyan(),
                schedule.workflow,
                schedule.at
            );
        }
    }
    println!("\n{}", "knowledge".bold());
    for source in project.knowledge.sources() {
        println!("  {source}");
    }
    Ok(())
}

async fn chat(args: &Args, agent_name: &str) -> Result<()> {
    let kit = load(args, true)?;
    let mut agent = kit.agent(agent_name)?;
    println!(
        "{} {} ({}). Empty line to quit.",
        "talking to".dimmed(),
        agent_name.cyan().bold(),
        agent.brain_name().dimmed()
    );
    loop {
        print!("{} ", "you >".cyan().bold());
        io::stdout().flush()?;
        let Some(line) = read_line().await else { break };
        if line.trim().is_empty() {
            break;
        }
        match agent.run_turn(&line).await {
            Ok(answer) => println!("{} {answer}\n", format!("{agent_name} >").green().bold()),
            Err(err) => println!("{} {err}\n", "error:".red()),
        }
    }
    print_usage(agent.session_usage());
    Ok(())
}

/// HTTP API + chat page, and optionally a Telegram bot, until Ctrl+C.
async fn serve(args: &Args) -> Result<()> {
    use std::sync::Arc;

    use engine_channels::{
        Notifier, PrintNotifier, Scheduler, SessionLimits, Sessions, TelegramConfig,
        TelegramNotifier, http, telegram,
    };

    let kit = load(args, false)?;
    let token = engine_brain::spec::read_key("AGENTKIT_TOKEN");
    let host: std::net::IpAddr = args
        .host
        .parse()
        .with_context(|| format!("'{}' is not an IP address", args.host))?;
    let address = std::net::SocketAddr::new(host, args.port);
    if !host.is_loopback() && token.is_none() && !args.public_chat {
        bail!(
            "set AGENTKIT_TOKEN before listening beyond this computer \
             (otherwise anyone on the network could use the agents and run up the bill)"
        );
    }

    // Telegram settings, checked before anything starts.
    let telegram_config = match &args.telegram {
        None => None,
        Some(agent) => {
            kit.project().agent(agent)?;
            let token_var = &args.telegram_token_var;
            let bot_token = engine_brain::spec::read_key(token_var).with_context(|| {
                format!(
                    "no {token_var} saved. Create a bot with @BotFather in Telegram, then run: \
                     setx {token_var} \"PASTE-THE-BOT-TOKEN\" and open a new terminal"
                )
            })?;
            let allowed_var = &args.telegram_allowed_var;
            let allowed = match engine_brain::spec::read_key(allowed_var) {
                Some(text) => engine_channels::telegram::parse_chat_ids(&text)
                    .map_err(|err| anyhow::anyhow!("{allowed_var}: {err}"))?,
                None => Vec::new(),
            };
            let mut config = TelegramConfig::new(bot_token, agent.clone());
            config.allowed_chats = allowed;
            config.subscribers_file = Some(kit.project().data_dir().join("telegram_chats.json"));
            Some(config)
        }
    };

    let sessions = Arc::new(Sessions::new(kit, SessionLimits::default()));

    let shown = if host.is_loopback() {
        format!("http://localhost:{}", args.port)
    } else {
        format!("http://{address}")
    };
    println!(
        "{} chat page and API at {}",
        "serving".green().bold(),
        shown.bold()
    );
    println!(
        "{}",
        if token.is_some() {
            "API calls need the AGENTKIT_TOKEN as a Bearer token".to_string()
        } else if !host.is_loopback() {
            "no AGENTKIT_TOKEN set: only chat is open (see below)".to_string()
        } else {
            "no AGENTKIT_TOKEN set, so only this computer can connect".to_string()
        }
        .dimmed()
    );
    if let Some(config) = &telegram_config {
        println!(
            "{} Telegram messages go to {}",
            "also".green().bold(),
            config.agent.cyan()
        );
        if config.allowed_chats.is_empty() {
            println!(
                "{}",
                format!(
                    "  anyone who finds this bot can use it. To make it private: send /id to the bot, \
                     then  setx {} \"YOUR-CHAT-ID\"",
                    args.telegram_allowed_var
                )
                .yellow()
            );
        }
    }

    // Schedules: results go to Telegram if it's on, else to this terminal.
    let schedules = !sessions.kit().project().schedules.is_empty();
    let scheduler = if schedules {
        let notifier: Arc<dyn Notifier> = match &telegram_config {
            Some(config) => Arc::new(TelegramNotifier::new(sessions.clone(), config.clone())?),
            None => Arc::new(PrintNotifier),
        };
        for schedule in sessions.kit().project().schedules.values() {
            let days = if schedule.days.is_empty() {
                "every day".to_string()
            } else {
                schedule.days.join(", ")
            };
            println!(
                "{} {} at {} ({days})",
                "schedule".green().bold(),
                schedule.workflow.cyan(),
                schedule.at
            );
        }
        Some(Scheduler::new(sessions.kit().clone(), notifier).run())
    } else {
        None
    };
    let scheduler = async move {
        match scheduler {
            Some(run) => run.await,
            None => std::future::pending().await,
        }
    };

    // Usage counts to GitHub (counts only), every 6 hours.
    let usage_task = match &args.publish_usage {
        Some(url) => {
            let root = sessions.kit().project().root.clone();
            let clone_dir = sessions.kit().project().data_dir().join("usage-repo");
            println!(
                "{} user count to {} (branch '{}', every 6 hours; counts only)",
                "publishing".green().bold(),
                url,
                usage::BRANCH
            );
            Some(tokio::spawn(usage::run(
                root,
                url.clone(),
                clone_dir,
                std::time::Duration::from_secs(6 * 60 * 60),
            )))
        }
        None => None,
    };

    if args.public_chat {
        println!(
            "{}",
            "public chat: anyone can chat; workflows and approvals need AGENTKIT_TOKEN (off without it)"
                .yellow()
        );
    }
    let api = http::serve_with(
        sessions.clone(),
        address,
        engine_channels::ServeOptions {
            token,
            public_chat: args.public_chat,
        },
    );
    let bot = async move {
        match telegram_config {
            Some(config) => telegram::run(sessions, config).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        result = api => result.context("the HTTP server stopped")?,
        result = bot => result.context("the Telegram bot stopped")?,
        _ = scheduler => {}
        _ = tokio::signal::ctrl_c() => println!("stopped"),
    }
    if let Some(task) = usage_task {
        task.abort();
    }
    Ok(())
}

/// One line from the terminal, without blocking the async runtime.
async fn read_line() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        match io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end().to_string()),
        }
    })
    .await
    .ok()
    .flatten()
}

fn print_usage(usage: &UsageTotals) {
    if usage.calls == 0 {
        return;
    }
    let cost = if usage.cost_usd > 0.0 {
        format!(", about ${:.4}", usage.cost_usd)
    } else {
        String::new()
    };
    println!(
        "{}",
        format!(
            "{} model calls, {} tokens in, {} out{cost}",
            usage.calls, usage.input_tokens, usage.output_tokens
        )
        .dimmed()
    );
}

fn status_text(status: &RunStatus) -> String {
    match status {
        RunStatus::Done => "done".green().to_string(),
        RunStatus::WaitingApproval { step, .. } => format!("waiting for approval at '{step}'")
            .yellow()
            .to_string(),
        RunStatus::Rejected { step, .. } => format!("rejected at '{step}'").red().to_string(),
        RunStatus::Failed { step, error } => format!(
            "failed{}: {error}",
            step.as_ref()
                .map(|s| format!(" at '{s}'"))
                .unwrap_or_default()
        )
        .red()
        .to_string(),
        RunStatus::Running => "running (or stopped mid-way)".to_string(),
    }
}

fn print_run(run: &RunRecord, detailed: bool) {
    println!(
        "\n{} {}  {}",
        "run".bold(),
        run.id,
        format!("({})", run.workflow).dimmed()
    );
    if detailed {
        for (name, value) in &run.inputs {
            println!(
                "  {} {name} = {}",
                "input".dimmed(),
                engine_flow::template::to_text(value)
            );
        }
        for step in &run.steps {
            let outcome = match step.outcome {
                StepOutcome::Done => "done".green(),
                StepOutcome::Skipped => "skipped".dimmed(),
                StepOutcome::Approved => "approved".green(),
            };
            println!("  {} {} {}", "step".dimmed(), step.id.cyan(), outcome);
            if !step.output.is_null() {
                let text = match &step.output {
                    Value::String(text) => text.clone(),
                    other => serde_json::to_string_pretty(other).unwrap_or_default(),
                };
                for line in text.lines() {
                    println!("       {line}");
                }
            }
        }
    }
    println!("  status: {}", status_text(&run.status));
    match &run.status {
        RunStatus::WaitingApproval { message, .. } => {
            println!("\n{}\n", message);
            println!(
                "approve:  agentkit approve {}\nreject:   agentkit approve {} --reject --note \"why\"",
                run.id, run.id
            );
        }
        RunStatus::Done => {
            if let Some(output) = &run.output
                && !output.is_empty()
            {
                println!("\n{output}\n");
            }
        }
        _ => {}
    }
    if run.brain_calls > 0 {
        let cost = if run.cost_usd > 0.0 {
            format!(", about ${:.4}", run.cost_usd)
        } else {
            String::new()
        };
        println!(
            "{}",
            format!("{} model calls{cost}", run.brain_calls).dimmed()
        );
    }
}

/// Shows agents working: tool calls as they happen.
struct PrintEvents;

impl EventSink for PrintEvents {
    fn emit(&self, event: AgentEvent) {
        match event {
            AgentEvent::ToolCallStarted { summary, .. } => {
                eprintln!("    {} {}", "->".yellow(), summary.yellow());
            }
            AgentEvent::ToolCallFinished {
                name,
                success: false,
                preview,
            } => {
                eprintln!("    {} {name}: {}", "x".red(), preview.red());
            }
            AgentEvent::ToolCallDenied { name, .. } => {
                eprintln!("    {} {name}", "not allowed:".yellow());
            }
            _ => {}
        }
    }
}

/// Shows workflow steps as they run.
struct PrintSteps;

impl FlowObserver for PrintSteps {
    fn step_started(&self, _run: &str, step: &str, kind: &str) {
        eprintln!(
            "  {} {} {}",
            "step".dimmed(),
            step.cyan(),
            format!("({kind})").dimmed()
        );
    }

    fn step_finished(&self, _run: &str, step: &str, outcome: &str) {
        if outcome != "done" {
            eprintln!("  {} {} {}", "step".dimmed(), step.cyan(), outcome.dimmed());
        }
    }
}

/// Asks y/n in the terminal before an agent does anything risky.
struct AskInTerminal;

#[async_trait]
impl Confirmer for AskInTerminal {
    async fn confirm(&self, request: &ConfirmRequest) -> bool {
        eprint!(
            "  {} {} ({}). Allow? [y/N] ",
            "!".yellow().bold(),
            request.summary.bold(),
            request.risk
        );
        let _ = io::stderr().flush();
        read_line()
            .await
            .is_some_and(|answer| matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_and_words_are_separated() {
        let mut args = Args::parse(
            [
                "approve", "123", "--reject", "--note", "too long", "-p", "client",
            ]
            .map(String::from)
            .to_vec(),
        )
        .unwrap();
        assert_eq!(args.next().as_deref(), Some("approve"));
        assert_eq!(args.next().as_deref(), Some("123"));
        assert!(args.reject);
        assert_eq!(args.note, "too long");
        assert_eq!(args.project, PathBuf::from("client"));
        assert!(args.rest().is_empty());

        let args = Args::parse(
            ["serve", "--port", "9000", "--telegram", "desk"]
                .map(String::from)
                .to_vec(),
        )
        .unwrap();
        assert_eq!((args.port, args.telegram.as_deref()), (9000, Some("desk")));
        assert!(Args::parse(vec!["--port".into(), "x".into()]).is_err());
    }

    #[test]
    fn inputs_split_on_the_first_equals() {
        let inputs = parse_inputs(&["message=a=b".to_string()]).unwrap();
        assert_eq!(inputs["message"], "a=b");
        assert!(parse_inputs(&["oops".to_string()]).is_err());
    }
}
