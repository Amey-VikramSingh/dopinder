//! [`Kit`]: a loaded project plus everything needed to run it: a way to
//! make brains, the tools the app offers, and where runs are stored.
//!
//! Apps (CLI, HTTP server, a client's custom binary) build one Kit and then
//! call [`Kit::ask`] for agents or [`Kit::start`] for workflows.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use engine_core::{
    Agent, AgentConfig, AlwaysDeny, Brain, BrainError, ConfirmRequest, Confirmer, EventSink,
    NoopEventSink, RiskLevel, Tool, ToolContext, ToolError, ToolRegistry, UsageTotals, parse_args,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::info;

use crate::{
    error::FlowError,
    knowledge::SearchKnowledgeTool,
    project::{AgentSpec, MAX_AGENT_DEPTH, Project},
    records::{ReadRecordsTool, SaveRecordTool},
    store::RunStore,
};

/// Makes a brain from a spec like `gemini:gemini-3.5-flash`. Tests swap in
/// a scripted brain here.
pub type BrainFactory = Arc<dyn Fn(&str) -> Result<Box<dyn Brain>, BrainError> + Send + Sync>;

/// Hears about workflow progress (for a terminal, a web page, logs).
pub trait FlowObserver: Send + Sync {
    fn step_started(&self, _run: &str, _step: &str, _kind: &str) {}
    fn step_finished(&self, _run: &str, _step: &str, _outcome: &str) {}
}

struct NoopObserver;
impl FlowObserver for NoopObserver {}

/// Usage of a whole request, helpers included.
pub(crate) type Meter = Arc<Mutex<UsageTotals>>;

pub(crate) struct KitInner {
    pub project: Project,
    pub brains: BrainFactory,
    /// Every tool the app offers. Each agent gets only the ones it names.
    pub tools: ToolRegistry,
    pub events: Arc<dyn EventSink>,
    pub confirmer: Arc<dyn Confirmer>,
    pub observer: Arc<dyn FlowObserver>,
    pub store: RunStore,
}

#[derive(Clone)]
pub struct Kit {
    pub(crate) inner: Arc<KitInner>,
}

pub struct KitBuilder {
    project: Project,
    brains: BrainFactory,
    tools: ToolRegistry,
    events: Arc<dyn EventSink>,
    confirmer: Arc<dyn Confirmer>,
    observer: Arc<dyn FlowObserver>,
}

impl KitBuilder {
    /// Replace how brains are made (default: [`engine_brain::build_brain`]).
    pub fn brains(
        mut self,
        factory: impl Fn(&str) -> Result<Box<dyn Brain>, BrainError> + Send + Sync + 'static,
    ) -> Self {
        self.brains = Arc::new(factory);
        self
    }

    /// Offer a tool to the project's agents (they still have to list it).
    pub fn tool(mut self, tool: impl Tool + 'static) -> Self {
        self.tools.register(tool);
        self
    }

    /// Agent events (tool calls...), e.g. to print them.
    pub fn events(mut self, events: impl EventSink + 'static) -> Self {
        self.events = Arc::new(events);
        self
    }

    /// Who approves risky tool calls inside agents. Default: nobody, so
    /// agents can only use safe tools unless the app provides a person.
    pub fn confirmer(mut self, confirmer: impl Confirmer + 'static) -> Self {
        self.confirmer = Arc::new(confirmer);
        self
    }

    pub fn observer(mut self, observer: impl FlowObserver + 'static) -> Self {
        self.observer = Arc::new(observer);
        self
    }

    pub fn build(mut self) -> Kit {
        let data = self.project.data_dir();
        self.tools
            .register(SearchKnowledgeTool::new(self.project.knowledge.clone()));
        self.tools.register(SaveRecordTool::new());
        self.tools.register(ReadRecordsTool::new());
        Kit {
            inner: Arc::new(KitInner {
                store: RunStore::new(data.join("runs")),
                project: self.project,
                brains: self.brains,
                tools: self.tools,
                events: self.events,
                confirmer: self.confirmer,
                observer: self.observer,
            }),
        }
    }
}

impl Kit {
    pub fn builder(project: Project) -> KitBuilder {
        KitBuilder {
            project,
            brains: Arc::new(|spec: &str| engine_brain::build_brain(spec)),
            tools: ToolRegistry::new(),
            events: Arc::new(NoopEventSink),
            confirmer: Arc::new(AlwaysDeny),
            observer: Arc::new(NoopObserver),
        }
    }

    pub fn project(&self) -> &Project {
        &self.inner.project
    }

    pub fn store(&self) -> &RunStore {
        &self.inner.store
    }

    /// Names of every tool agents may list.
    pub fn tool_names(&self) -> Vec<&str> {
        self.inner.tools.names().collect()
    }

    /// Problems in the project's files. Empty = ready.
    pub fn check(&self) -> Vec<String> {
        self.inner.project.check(&self.tool_names())
    }

    /// A ready agent for a conversation (keeps history between turns).
    pub fn agent(&self, name: &str) -> Result<Agent, FlowError> {
        self.agent_for(name, None)
    }

    /// Like [`Kit::agent`], for one person: a `per_user` agent then keeps
    /// its records in that person's own folder.
    pub fn agent_for(&self, name: &str, user: Option<&str>) -> Result<Agent, FlowError> {
        self.inner
            .build_agent(name, 0, &new_meter(), user)
            .map(|(agent, _)| agent)
    }

    /// One request to an agent, start to finish. Returns its answer and
    /// what it cost, helpers included.
    pub async fn ask(
        &self,
        agent: &str,
        request: &str,
    ) -> Result<(String, UsageTotals), FlowError> {
        let meter = new_meter();
        let answer = self
            .inner
            .ask_at_depth(agent, request, 0, &meter, None)
            .await?;
        let usage = *meter.lock().unwrap();
        Ok((answer, usage))
    }
}

pub(crate) fn new_meter() -> Meter {
    Arc::new(Mutex::new(UsageTotals::default()))
}

impl KitInner {
    /// Build an agent from its spec. `depth` counts hand-offs, so helper
    /// agents can't call each other forever.
    pub fn build_agent(
        self: &Arc<Self>,
        name: &str,
        depth: usize,
        meter: &Meter,
        user: Option<&str>,
    ) -> Result<(Agent, String), FlowError> {
        let spec = self.project.agent(name)?;
        let brain_spec = self.project.brain_for(spec);
        let brain = (self.brains)(&brain_spec)?;

        let mut tools = ToolRegistry::new();
        for tool in &spec.tools {
            let tool = self.tools.get(tool).ok_or_else(|| {
                FlowError::Input(format!("agent '{name}' lists unknown tool '{tool}'"))
            })?;
            tools.register_arc(tool);
        }
        if spec.knowledge
            && let Some(search) = self.tools.get(SearchKnowledgeTool::NAME)
        {
            tools.register_arc(search);
        }
        if depth + 1 < MAX_AGENT_DEPTH {
            for helper in &spec.agents {
                let helper_spec = self.project.agent(helper)?;
                tools.register(AgentTool {
                    kit: self.clone(),
                    tool_name: format!("ask_{helper}"),
                    agent: helper.clone(),
                    description: helper_spec.description.clone(),
                    depth: depth + 1,
                    meter: meter.clone(),
                    user: user.map(str::to_string),
                });
            }
        }

        let config = AgentConfig {
            name: spec.name.clone(),
            system_prompt: system_prompt(&self.project, spec),
            max_steps: spec.max_steps.unwrap_or(8),
            data_dir: match user {
                Some(user) if spec.per_user => self.project.user_dir(user),
                _ => self.project.data_dir(),
            },
            ..AgentConfig::default()
        };
        let agent = Agent::builder(config, brain)
            .tools(tools)
            .events(SharedSink(self.events.clone()))
            .confirmer(SharedConfirmer(self.confirmer.clone()))
            .build();
        Ok((agent, brain_spec))
    }

    pub async fn ask_at_depth(
        self: &Arc<Self>,
        agent: &str,
        request: &str,
        depth: usize,
        meter: &Meter,
        user: Option<&str>,
    ) -> Result<String, FlowError> {
        let (mut agent, brain) = self.build_agent(agent, depth, meter, user)?;
        info!(agent = %agent.config().name, %brain, depth, "agent request");
        let result = agent.run_turn(request).await;
        meter.lock().unwrap().merge(agent.last_turn_usage());
        Ok(result?)
    }
}

/// The system prompt: the agent's own instructions, plus how to use what
/// the engine gave it.
fn system_prompt(project: &Project, spec: &AgentSpec) -> String {
    let mut prompt = spec.instructions.trim().to_string();
    prompt.push_str(&format!(
        "\n\nYou work for {}. Never invent facts about the business.",
        project.info.name
    ));
    if spec.knowledge {
        prompt.push_str(
            " Look up business details with search_knowledge before answering, and \
             answer only from what it finds. If it finds nothing, say so honestly.",
        );
    }
    if !spec.agents.is_empty() {
        prompt.push_str(
            " You can hand parts of a request to colleagues with the ask_* tools; \
             give them everything they need in one message.",
        );
    }
    prompt
}

/// "Agent as a tool": another agent, called with one request.
struct AgentTool {
    kit: Arc<KitInner>,
    tool_name: String,
    agent: String,
    description: String,
    depth: usize,
    meter: Meter,
    /// The person the calling agent is talking to, passed on.
    user: Option<String>,
}

#[derive(Deserialize)]
struct AgentToolArgs {
    request: String,
}

#[async_trait]
impl Tool for AgentTool {
    fn name(&self) -> &str {
        &self.tool_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "request": { "type": "string", "description": "The full request, with every detail the colleague needs" }
            },
            "required": ["request"]
        })
    }

    /// The helper's own tools go through their own safety checks.
    fn risk(&self, _args: &Value) -> RiskLevel {
        RiskLevel::Safe
    }

    fn describe_call(&self, _args: &Value) -> String {
        format!("ask {}", self.agent)
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let args: AgentToolArgs = parse_args(args)?;
        self.kit
            .ask_at_depth(
                &self.agent,
                &args.request,
                self.depth,
                &self.meter,
                self.user.as_deref(),
            )
            .await
            .map_err(|err| ToolError::Failed(format!("{} could not help: {err}", self.agent)))
    }
}

struct SharedSink(Arc<dyn EventSink>);
impl EventSink for SharedSink {
    fn emit(&self, event: engine_core::AgentEvent) {
        self.0.emit(event);
    }
}

struct SharedConfirmer(Arc<dyn Confirmer>);
#[async_trait]
impl Confirmer for SharedConfirmer {
    async fn confirm(&self, request: &ConfirmRequest) -> bool {
        self.0.confirm(request).await
    }
}
