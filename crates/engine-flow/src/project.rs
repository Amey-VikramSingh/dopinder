//! A project: one client's agents, workflows and knowledge, as a folder.
//!
//! ```text
//! coaching-desk/
//!   project.toml        name, default model
//!   agents/*.toml       one file per agent (file name = agent name)
//!   workflows/*.toml    one file per workflow
//!   knowledge/          .md / .txt files the agents can search
//!   data/               written by the engine: runs/, records/
//! ```
//!
//! A new client agent is a new folder, not new code.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use engine_brain::check_spec;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    error::FlowError,
    knowledge::{KnowledgeBase, SearchKnowledgeTool},
    records::{ReadRecordsTool, SaveRecordTool},
    template::placeholders,
};

/// `project.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Model used by agents that don't name their own, e.g.
    /// `"gemini:gemini-3.5-flash,gemini:gemini-3.5-flash-lite"`.
    #[serde(default = "default_brain")]
    pub brain: String,
}

fn default_brain() -> String {
    engine_brain::spec::LOCAL_DEFAULT.to_string()
}

/// `agents/<name>.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    /// From the file name.
    #[serde(skip)]
    pub name: String,
    /// One line: what this agent is for. Other agents see it when they can
    /// call this one.
    #[serde(default)]
    pub description: String,
    /// The agent's job, rules and tone.
    pub instructions: String,
    /// Overrides the project's model.
    pub brain: Option<String>,
    /// Tools it may use, by name.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Other agents it may hand work to (each becomes an `ask_<name>` tool).
    #[serde(default)]
    pub agents: Vec<String>,
    /// May it search the project's knowledge folder?
    #[serde(default)]
    pub knowledge: bool,
    /// Brain calls per request (default 8).
    pub max_steps: Option<usize>,
    /// Keep a separate data folder (records) for each person who talks to
    /// this agent, e.g. a coach with one practice log per student. Default:
    /// one shared folder, e.g. a front desk whose leads all go in one list.
    #[serde(default)]
    pub per_user: bool,
}

/// `workflows/<name>.toml`: fixed steps, run in order.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSpec {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub inputs: Vec<InputSpec>,
    pub steps: Vec<StepSpec>,
    /// What the run returns; defaults to the last step that ran.
    pub output: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "yes")]
    pub required: bool,
}

fn yes() -> bool {
    true
}

/// One step. `when` skips it unless the condition holds.
#[derive(Debug, Clone, Deserialize)]
pub struct StepSpec {
    pub id: String,
    pub when: Option<String>,
    #[serde(flatten)]
    pub kind: StepKind,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepKind {
    /// An agent handles `prompt` with its tools; the output is its reply.
    Agent { agent: String, prompt: String },
    /// One model call that must return JSON. Give `fields` (name ->
    /// description; "one of: a, b, c" makes a fixed choice) or a full
    /// JSON `schema`. `agent` lends its instructions and model.
    Extract {
        prompt: String,
        agent: Option<String>,
        brain: Option<String>,
        fields: Option<BTreeMap<String, String>>,
        schema: Option<Value>,
    },
    /// Run a tool directly with these arguments (templates allowed).
    Tool {
        tool: String,
        #[serde(default)]
        args: Map<String, Value>,
    },
    /// Pause until a person approves or rejects. The output is
    /// `{"approved": true, "note": "..."}`.
    Approval { message: String },
    /// Plain text from a template; no model call.
    Template { text: String },
}

impl StepKind {
    pub fn label(&self) -> &'static str {
        match self {
            StepKind::Agent { .. } => "agent",
            StepKind::Extract { .. } => "extract",
            StepKind::Tool { .. } => "tool",
            StepKind::Approval { .. } => "approval",
            StepKind::Template { .. } => "template",
        }
    }

    /// The JSON schema an `extract` step asks for.
    pub fn extract_schema(&self) -> Option<Value> {
        let StepKind::Extract { fields, schema, .. } = self else {
            return None;
        };
        if let Some(schema) = schema {
            return Some(schema.clone());
        }
        let fields = fields.as_ref()?;
        let mut properties = Map::new();
        for (name, description) in fields {
            let mut property = json!({ "type": "string", "description": description });
            if let Some(list) = description.trim().strip_prefix("one of:") {
                let choices: Vec<Value> = list
                    .split(',')
                    .map(|choice| json!(choice.trim()))
                    .filter(|choice| choice != &json!(""))
                    .collect();
                property["enum"] = Value::Array(choices);
            }
            properties.insert(name.clone(), property);
        }
        Some(json!({
            "type": "object",
            "properties": properties,
            "required": fields.keys().collect::<Vec<_>>(),
        }))
    }
}

/// `schedules/<name>.toml`: run a workflow by itself at a time of day.
/// The app decides where the result goes (e.g. Telegram).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleSpec {
    #[serde(skip)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub workflow: String,
    /// Local time, 24-hour "HH:MM".
    pub at: String,
    /// Days to run on: mon, tue, wed, thu, fri, sat, sun. Empty = every day.
    #[serde(default)]
    pub days: Vec<String>,
    #[serde(default)]
    pub inputs: Map<String, Value>,
    /// Run once for each person the app can reach (e.g. each Telegram chat),
    /// with that person's own data folder, and send each their own result.
    /// Default: run once and send the result to everyone.
    #[serde(default)]
    pub per_user: bool,
}

impl ScheduleSpec {
    /// `at` as (hour, minute).
    pub fn time(&self) -> Option<(u32, u32)> {
        let (hour, minute) = self.at.trim().split_once(':')?;
        let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
        (hour < 24 && minute < 60).then_some((hour, minute))
    }

    /// The days as chrono weekdays; `None` if one isn't a day name.
    pub fn weekdays(&self) -> Option<Vec<chrono::Weekday>> {
        self.days
            .iter()
            .map(|day| {
                day.trim()
                    .to_lowercase()
                    .get(..3)?
                    .parse::<chrono::Weekday>()
                    .ok()
            })
            .collect()
    }
}

/// Tools every project has, whatever the app registers.
pub const BUILT_IN_TOOLS: &[&str] = &[
    SearchKnowledgeTool::NAME,
    SaveRecordTool::NAME,
    ReadRecordsTool::NAME,
];

/// Agents can hand work to agents that hand work on, this deep.
pub const MAX_AGENT_DEPTH: usize = 3;

#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    pub info: ProjectInfo,
    pub agents: BTreeMap<String, AgentSpec>,
    pub workflows: BTreeMap<String, WorkflowSpec>,
    pub schedules: BTreeMap<String, ScheduleSpec>,
    pub knowledge: Arc<KnowledgeBase>,
}

impl Project {
    /// Read a project folder. Fails on the first file that can't be parsed;
    /// [`Project::check`] then finds problems *between* files.
    pub fn load(root: impl AsRef<Path>) -> Result<Self, FlowError> {
        let root = root.as_ref().to_path_buf();
        let info_path = root.join("project.toml");
        let info: ProjectInfo = read_toml(&info_path)?;

        let mut agents = BTreeMap::new();
        for (name, path) in toml_files(&root.join("agents"))? {
            let mut agent: AgentSpec = read_toml(&path)?;
            agent.name = name.clone();
            agents.insert(name, agent);
        }
        let mut workflows = BTreeMap::new();
        for (name, path) in toml_files(&root.join("workflows"))? {
            let mut workflow: WorkflowSpec = read_toml(&path)?;
            workflow.name = name.clone();
            workflows.insert(name, workflow);
        }
        let mut schedules = BTreeMap::new();
        for (name, path) in toml_files(&root.join("schedules"))? {
            let mut schedule: ScheduleSpec = read_toml(&path)?;
            schedule.name = name.clone();
            schedules.insert(name, schedule);
        }
        let knowledge = Arc::new(KnowledgeBase::load(&root.join("knowledge"))?);
        Ok(Self {
            root,
            info,
            agents,
            workflows,
            schedules,
            knowledge,
        })
    }

    /// Where the engine writes (runs, records).
    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    /// One person's own data folder (for `per_user` agents and schedules).
    /// The id is reduced to safe characters so it can't leave the folder.
    pub fn user_dir(&self, user: &str) -> PathBuf {
        let safe: String = user
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(80)
            .collect();
        self.data_dir()
            .join("users")
            .join(if safe.is_empty() { "_" } else { &safe })
    }

    pub fn agent(&self, name: &str) -> Result<&AgentSpec, FlowError> {
        self.agents
            .get(name)
            .ok_or_else(|| FlowError::UnknownAgent(name.to_string()))
    }

    pub fn workflow(&self, name: &str) -> Result<&WorkflowSpec, FlowError> {
        self.workflows
            .get(name)
            .ok_or_else(|| FlowError::UnknownWorkflow(name.to_string()))
    }

    /// The model spec an agent uses.
    pub fn brain_for(&self, agent: &AgentSpec) -> String {
        agent
            .brain
            .clone()
            .unwrap_or_else(|| self.info.brain.clone())
    }

    /// Every problem found, as readable lines. Empty = ready to run.
    /// `tools` is the app's tool catalogue (built-ins are always allowed).
    pub fn check(&self, tools: &[&str]) -> Vec<String> {
        let mut problems = Vec::new();
        let known_tool = |name: &str| tools.contains(&name) || BUILT_IN_TOOLS.contains(&name);

        if let Err(err) = check_spec(&self.info.brain) {
            problems.push(format!("project.toml: brain: {err}"));
        }
        if self.agents.is_empty() && self.workflows.is_empty() {
            problems.push("no agents or workflows yet: add files to agents/ or workflows/".into());
        }

        for agent in self.agents.values() {
            let at = format!("agents/{}.toml", agent.name);
            if !is_identifier(&agent.name) {
                problems.push(format!(
                    "{at}: rename the file to letters, digits and _ only"
                ));
            }
            if agent.instructions.trim().is_empty() {
                problems.push(format!("{at}: instructions are empty"));
            }
            if let Some(brain) = &agent.brain
                && let Err(err) = check_spec(brain)
            {
                problems.push(format!("{at}: brain: {err}"));
            }
            for tool in &agent.tools {
                if !known_tool(tool) {
                    problems.push(format!("{at}: unknown tool '{tool}'"));
                }
            }
            for helper in &agent.agents {
                if helper == &agent.name {
                    problems.push(format!("{at}: an agent can't hand work to itself"));
                } else if !self.agents.contains_key(helper) {
                    problems.push(format!("{at}: unknown agent '{helper}'"));
                } else if self.agents[helper].description.trim().is_empty() {
                    problems.push(format!(
                        "agents/{helper}.toml: needs a description, because '{}' can call it",
                        agent.name
                    ));
                }
            }
            if agent.knowledge && self.knowledge.is_empty() {
                problems.push(format!(
                    "{at}: knowledge = true, but the knowledge/ folder has no .md or .txt files"
                ));
            }
        }

        for workflow in self.workflows.values() {
            self.check_workflow(workflow, &known_tool, &mut problems);
        }
        for schedule in self.schedules.values() {
            let at = format!("schedules/{}.toml", schedule.name);
            if schedule.time().is_none() {
                problems.push(format!(
                    "{at}: at = \"{}\" should be a 24-hour time like \"08:30\"",
                    schedule.at
                ));
            }
            if schedule.weekdays().is_none() {
                problems.push(format!("{at}: days should be like [\"mon\", \"thu\"]"));
            }
            match self.workflows.get(&schedule.workflow) {
                None => problems.push(format!("{at}: unknown workflow '{}'", schedule.workflow)),
                Some(workflow) => {
                    for input in &workflow.inputs {
                        if input.required && !schedule.inputs.contains_key(&input.name) {
                            problems.push(format!(
                                "{at}: the workflow needs the input '{}'",
                                input.name
                            ));
                        }
                    }
                    for name in schedule.inputs.keys() {
                        if !workflow.inputs.iter().any(|i| &i.name == name) {
                            problems.push(format!("{at}: the workflow has no input '{name}'"));
                        }
                    }
                }
            }
        }
        problems
    }

    fn check_workflow(
        &self,
        workflow: &WorkflowSpec,
        known_tool: &dyn Fn(&str) -> bool,
        problems: &mut Vec<String>,
    ) {
        let at = format!("workflows/{}.toml", workflow.name);
        if workflow.steps.is_empty() {
            problems.push(format!("{at}: no steps"));
        }
        let inputs: HashSet<&str> = workflow.inputs.iter().map(|i| i.name.as_str()).collect();
        if inputs.len() != workflow.inputs.len() {
            problems.push(format!("{at}: two inputs have the same name"));
        }
        let mut earlier: HashSet<&str> = HashSet::new();

        // A template may use inputs and the steps before it.
        let check_text =
            |text: &str, earlier: &HashSet<&str>, place: &str, problems: &mut Vec<String>| {
                for path in placeholders(text) {
                    let mut parts = path.split('.');
                    match (parts.next(), parts.next()) {
                        (Some("input"), Some(name)) if inputs.contains(name) => {}
                        (Some("input"), Some(name)) => problems.push(format!(
                            "{place}: '{{{{{path}}}}}': no input called '{name}'"
                        )),
                        (Some("steps"), Some(id)) if earlier.contains(id) => {}
                        (Some("steps"), Some(id)) => problems.push(format!(
                            "{place}: '{{{{{path}}}}}': no earlier step called '{id}'"
                        )),
                        _ => problems.push(format!(
                            "{place}: '{{{{{path}}}}}' should start with input. or steps."
                        )),
                    }
                }
            };

        for step in &workflow.steps {
            let place = format!("{at}: step '{}'", step.id);
            if !is_identifier(&step.id) {
                problems.push(format!("{place}: ids use letters, digits and _ only"));
            }
            if earlier.contains(step.id.as_str()) {
                problems.push(format!("{place}: the id is used twice"));
            }
            if let Some(when) = &step.when {
                check_text(when, &earlier, &place, problems);
            }
            match &step.kind {
                StepKind::Agent { agent, prompt } => {
                    if !self.agents.contains_key(agent) {
                        problems.push(format!("{place}: unknown agent '{agent}'"));
                    }
                    check_text(prompt, &earlier, &place, problems);
                }
                StepKind::Extract {
                    prompt,
                    agent,
                    brain,
                    fields,
                    schema,
                } => {
                    check_text(prompt, &earlier, &place, problems);
                    if let Some(agent) = agent
                        && !self.agents.contains_key(agent)
                    {
                        problems.push(format!("{place}: unknown agent '{agent}'"));
                    }
                    if let Some(brain) = brain
                        && let Err(err) = check_spec(brain)
                    {
                        problems.push(format!("{place}: brain: {err}"));
                    }
                    match (fields, schema) {
                        (Some(_), Some(_)) => {
                            problems.push(format!("{place}: give fields or schema, not both"))
                        }
                        (None, None) => problems.push(format!(
                            "{place}: an extract step needs fields (or a JSON schema)"
                        )),
                        (Some(fields), None) if fields.is_empty() => {
                            problems.push(format!("{place}: fields is empty"))
                        }
                        _ => {}
                    }
                }
                StepKind::Tool { tool, args } => {
                    if !known_tool(tool) {
                        problems.push(format!("{place}: unknown tool '{tool}'"));
                    }
                    check_text(
                        &Value::Object(args.clone()).to_string(),
                        &earlier,
                        &place,
                        problems,
                    );
                }
                StepKind::Approval { message } => check_text(message, &earlier, &place, problems),
                StepKind::Template { text } => check_text(text, &earlier, &place, problems),
            }
            earlier.insert(step.id.as_str());
        }
        if let Some(output) = &workflow.output {
            check_text(output, &earlier, &format!("{at}: output"), problems);
        }
    }
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, FlowError> {
    let text = fs::read_to_string(path).map_err(|err| FlowError::load(path, err))?;
    toml::from_str(&text).map_err(|err| FlowError::load(path, err.message().to_string()))
}

/// `(stem, path)` of each `.toml` file in `dir`, sorted. No folder = none.
fn toml_files(dir: &Path) -> Result<Vec<(String, PathBuf)>, FlowError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| FlowError::load(dir, err))? {
        let path = entry.map_err(|err| FlowError::load(dir, err))?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("toml")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            files.push((stem.to_string(), path.clone()));
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn sample() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "project.toml",
            "name = \"Test\"\nbrain = \"ollama:qwen2.5:7b\"\n",
        );
        write(root, "knowledge/faq.md", "# Fees\nRs 100\n");
        write(
            root,
            "agents/desk.toml",
            "description = \"Front desk\"\ninstructions = \"Help.\"\nknowledge = true\ntools = [\"save_record\"]\n",
        );
        write(
            root,
            "workflows/enquiry.toml",
            r#"
inputs = [{ name = "message" }]
output = "{{steps.reply}}"

[[steps]]
id = "classify"
type = "extract"
prompt = "Message: {{input.message}}"
fields = { intent = "one of: fees, timing, other", name = "the sender's name, or empty" }

[[steps]]
id = "reply"
type = "agent"
agent = "desk"
when = "{{steps.classify.intent}} != other"
prompt = "{{input.message}}"
"#,
        );
        dir
    }

    #[test]
    fn a_good_project_loads_clean() {
        let dir = sample();
        let project = Project::load(dir.path()).unwrap();
        assert_eq!(project.info.name, "Test");
        assert_eq!(project.agents["desk"].name, "desk");
        assert_eq!(project.workflows["enquiry"].steps.len(), 2);
        assert_eq!(project.knowledge.len(), 1);
        assert_eq!(project.check(&[]), Vec::<String>::new());
    }

    #[test]
    fn fields_become_a_schema_with_choices() {
        let dir = sample();
        let project = Project::load(dir.path()).unwrap();
        let schema = project.workflows["enquiry"].steps[0]
            .kind
            .extract_schema()
            .unwrap();
        assert_eq!(
            schema["properties"]["intent"]["enum"],
            json!(["fees", "timing", "other"])
        );
        assert!(schema["properties"]["name"].get("enum").is_none());
        assert_eq!(schema["required"], json!(["intent", "name"]));
    }

    #[test]
    fn unknown_fields_are_load_errors() {
        let dir = sample();
        write(
            dir.path(),
            "agents/bad.toml",
            "instructions = \"x\"\ntols = []\n",
        );
        let err = Project::load(dir.path()).unwrap_err().to_string();
        assert!(err.contains("bad.toml") && err.contains("tols"), "{err}");
    }

    #[test]
    fn check_finds_broken_references() {
        let dir = sample();
        write(
            dir.path(),
            "agents/boss.toml",
            "instructions = \"x\"\nagents = [\"ghost\", \"boss\"]\ntools = [\"teleport\"]\nbrain = \"mystery:x\"\n",
        );
        write(
            dir.path(),
            "workflows/broken.toml",
            r#"
[[steps]]
id = "a"
type = "agent"
agent = "nobody"
prompt = "{{input.missing}} {{steps.later}}"

[[steps]]
id = "a"
type = "extract"
prompt = "x"
"#,
        );
        let project = Project::load(dir.path()).unwrap();
        let problems = project.check(&[]).join("\n");
        for expected in [
            "unknown agent 'ghost'",
            "can't hand work to itself",
            "unknown tool 'teleport'",
            "unknown provider 'mystery'",
            "unknown agent 'nobody'",
            "no input called 'missing'",
            "no earlier step called 'later'",
            "the id is used twice",
            "needs fields",
        ] {
            assert!(
                problems.contains(expected),
                "missing '{expected}' in:\n{problems}"
            );
        }
    }

    #[test]
    fn helpers_need_a_description() {
        let dir = sample();
        write(dir.path(), "agents/quiet.toml", "instructions = \"x\"\n");
        write(
            dir.path(),
            "agents/lead.toml",
            "instructions = \"x\"\nagents = [\"quiet\"]\n",
        );
        let project = Project::load(dir.path()).unwrap();
        assert!(
            project
                .check(&[])
                .join("\n")
                .contains("quiet.toml: needs a description")
        );
    }

    #[test]
    fn schedules_load_and_are_checked() {
        let dir = sample();
        write(
            dir.path(),
            "schedules/morning.toml",
            "workflow = \"enquiry\"\nat = \"08:05\"\ndays = [\"Mon\", \"thursday\"]\ninputs = { message = \"hi\" }\n",
        );
        let project = Project::load(dir.path()).unwrap();
        let morning = &project.schedules["morning"];
        assert_eq!(morning.time(), Some((8, 5)));
        assert_eq!(
            morning.weekdays(),
            Some(vec![chrono::Weekday::Mon, chrono::Weekday::Thu])
        );
        assert_eq!(project.check(&[]), Vec::<String>::new());

        write(
            dir.path(),
            "schedules/bad.toml",
            "workflow = \"nope\"\nat = \"25:00\"\ndays = [\"someday\"]\n",
        );
        write(
            dir.path(),
            "schedules/noinput.toml",
            "workflow = \"enquiry\"\nat = \"9:00\"\n",
        );
        let problems = Project::load(dir.path()).unwrap().check(&[]).join("\n");
        for expected in [
            "24-hour time",
            "days should be",
            "unknown workflow 'nope'",
            "needs the input 'message'",
        ] {
            assert!(
                problems.contains(expected),
                "missing '{expected}' in:\n{problems}"
            );
        }
    }
}
