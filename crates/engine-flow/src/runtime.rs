//! Running workflows: steps in order, each saved as it finishes, pausing at
//! approval steps and carrying on when someone answers.

use std::time::Instant;

use engine_core::{Message, RiskLevel, ToolContext, UsageTotals, ask_structured};
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use crate::{
    error::FlowError,
    kit::{Kit, new_meter},
    project::{StepKind, StepSpec, WorkflowSpec},
    store::{RunRecord, RunStatus, StepOutcome, StepRecord},
    template::{self, to_text},
};

impl Kit {
    /// Start a workflow. Returns when it finishes, fails, or stops for an
    /// approval; the record says which.
    pub async fn start(
        &self,
        workflow: &str,
        inputs: Map<String, Value>,
    ) -> Result<RunRecord, FlowError> {
        self.start_for(workflow, inputs, None).await
    }

    /// Start a workflow for one person: its tool steps and `per_user`
    /// agents use that person's own data folder.
    pub async fn start_for(
        &self,
        workflow: &str,
        inputs: Map<String, Value>,
        user: Option<&str>,
    ) -> Result<RunRecord, FlowError> {
        let spec = self.project().workflow(workflow)?;
        check_inputs(spec, &inputs)?;
        let mut run = RunRecord::new(workflow, inputs);
        run.user = user.map(str::to_string);
        self.store().save(&mut run)?;
        info!(run = %run.id, workflow, "run started");
        self.drive(run).await
    }

    /// Answer a run that is waiting for approval. Approved runs carry on
    /// from the next step; rejected ones stop.
    pub async fn approve(
        &self,
        run_id: &str,
        approved: bool,
        note: &str,
    ) -> Result<RunRecord, FlowError> {
        let mut run = self.store().load(run_id)?;
        let RunStatus::WaitingApproval { step, .. } = run.status.clone() else {
            return Err(FlowError::NotWaiting(run_id.to_string()));
        };
        if !approved {
            run.status = RunStatus::Rejected {
                step,
                note: note.to_string(),
            };
            self.store().save(&mut run)?;
            info!(run = %run.id, "run rejected");
            return Ok(run);
        }
        run.steps.push(StepRecord {
            id: step.clone(),
            outcome: StepOutcome::Approved,
            output: json!({ "approved": true, "note": note }),
            seconds: 0.0,
        });
        run.status = RunStatus::Running;
        self.store().save(&mut run)?;
        self.inner
            .observer
            .step_finished(&run.id, &step, "approved");
        self.drive(run).await
    }

    /// Run the steps not done yet.
    async fn drive(&self, mut run: RunRecord) -> Result<RunRecord, FlowError> {
        let spec = self.project().workflow(&run.workflow)?.clone();
        while run.steps.len() < spec.steps.len() {
            let step = &spec.steps[run.steps.len()];
            let context = run.context();

            if let Some(when) = &step.when {
                match template::condition(when, &context) {
                    Ok(true) => {}
                    Ok(false) => {
                        run.steps.push(StepRecord {
                            id: step.id.clone(),
                            outcome: StepOutcome::Skipped,
                            output: Value::Null,
                            seconds: 0.0,
                        });
                        self.store().save(&mut run)?;
                        self.inner
                            .observer
                            .step_finished(&run.id, &step.id, "skipped");
                        continue;
                    }
                    Err(err) => return self.fail(run, step, format!("when: {err}")),
                }
            }

            if let StepKind::Approval { message } = &step.kind {
                let message = match template::render(message, &context) {
                    Ok(message) => message,
                    Err(err) => return self.fail(run, step, err),
                };
                run.status = RunStatus::WaitingApproval {
                    step: step.id.clone(),
                    message,
                };
                self.store().save(&mut run)?;
                info!(run = %run.id, step = %step.id, "waiting for approval");
                self.inner
                    .observer
                    .step_finished(&run.id, &step.id, "waiting for approval");
                return Ok(run);
            }

            self.inner
                .observer
                .step_started(&run.id, &step.id, step.kind.label());
            let started = Instant::now();
            let mut usage = UsageTotals::default();
            let result = self.run_step(step, &run, &context, &mut usage).await;
            run.brain_calls += usage.calls;
            run.cost_usd += usage.cost_usd;
            match result {
                Ok(output) => {
                    run.steps.push(StepRecord {
                        id: step.id.clone(),
                        outcome: StepOutcome::Done,
                        output,
                        seconds: started.elapsed().as_secs_f64(),
                    });
                    self.store().save(&mut run)?;
                    self.inner.observer.step_finished(&run.id, &step.id, "done");
                }
                Err(err) => return self.fail(run, step, err),
            }
        }

        let context = run.context();
        let output = match &spec.output {
            Some(text) => match template::render(text, &context) {
                Ok(text) => text,
                Err(err) => {
                    run.status = RunStatus::Failed {
                        step: None,
                        error: format!("output: {err}"),
                    };
                    self.store().save(&mut run)?;
                    return Ok(run);
                }
            },
            None => run
                .steps
                .iter()
                .rev()
                .find(|step| step.outcome == StepOutcome::Done)
                .map(|step| to_text(&step.output))
                .unwrap_or_default(),
        };
        run.output = Some(output);
        run.status = RunStatus::Done;
        self.store().save(&mut run)?;
        info!(run = %run.id, cost_usd = run.cost_usd, "run finished");
        Ok(run)
    }

    fn fail(
        &self,
        mut run: RunRecord,
        step: &StepSpec,
        error: String,
    ) -> Result<RunRecord, FlowError> {
        warn!(run = %run.id, step = %step.id, %error, "step failed");
        run.status = RunStatus::Failed {
            step: Some(step.id.clone()),
            error,
        };
        self.store().save(&mut run)?;
        self.inner
            .observer
            .step_finished(&run.id, &step.id, "failed");
        Ok(run)
    }

    /// One step's work. Errors are text: they end up in the run record.
    async fn run_step(
        &self,
        step: &StepSpec,
        run: &RunRecord,
        context: &Value,
        usage: &mut UsageTotals,
    ) -> Result<Value, String> {
        match &step.kind {
            StepKind::Agent { agent, prompt } => {
                let prompt = template::render(prompt, context)?;
                let meter = new_meter();
                let result = self
                    .inner
                    .ask_at_depth(agent, &prompt, 0, &meter, run.user.as_deref())
                    .await;
                usage.merge(&meter.lock().unwrap());
                result.map(Value::String).map_err(|err| err.to_string())
            }
            StepKind::Extract {
                prompt,
                agent,
                brain,
                ..
            } => {
                let prompt = template::render(prompt, context)?;
                let schema = step.kind.extract_schema().ok_or("no fields or schema")?;
                let project = self.project();
                let agent_spec = match agent {
                    Some(name) => Some(project.agent(name).map_err(|err| err.to_string())?),
                    None => None,
                };
                let brain_spec = brain
                    .clone()
                    .or_else(|| agent_spec.map(|spec| project.brain_for(spec)))
                    .unwrap_or_else(|| project.info.brain.clone());
                let brain = (self.inner.brains)(&brain_spec).map_err(|err| err.to_string())?;
                let system = match agent_spec {
                    Some(spec) => format!(
                        "{}\n\nFor this task, reply only with JSON matching the schema.",
                        spec.instructions.trim()
                    ),
                    None => "You read text and pull out exactly the information asked for. \
                             Reply only with JSON matching the schema. Use an empty string \
                             for anything the text doesn't say; never invent details."
                        .to_string(),
                };
                let messages = [Message::system(system), Message::user(prompt)];
                let reply = ask_structured::<Value>(brain.as_ref(), &messages, &schema)
                    .await
                    .map_err(|err| err.to_string())?;
                usage.merge(&reply.usage);
                Ok(reply.value)
            }
            StepKind::Tool { tool, args } => {
                let tool_impl = self
                    .inner
                    .tools
                    .get(tool)
                    .ok_or_else(|| format!("unknown tool '{tool}'"))?;
                let args = template::render_value(&Value::Object(args.clone()), context)?;
                // A workflow author chose this call, so it runs without
                // asking, except irreversible ones, which need a person to
                // have approved earlier in this run.
                if tool_impl.risk(&args) >= RiskLevel::Dangerous
                    && !run
                        .steps
                        .iter()
                        .any(|step| step.outcome == StepOutcome::Approved)
                {
                    return Err(format!(
                        "'{tool}' can't be undone, so put an approval step before it"
                    ));
                }
                let ctx = ToolContext {
                    data_dir: match &run.user {
                        Some(user) => self.project().user_dir(user),
                        None => self.project().data_dir(),
                    },
                };
                tool_impl
                    .run(args, &ctx)
                    .await
                    .map(Value::String)
                    .map_err(|err| err.to_string())
            }
            StepKind::Template { text } => template::render(text, context).map(Value::String),
            StepKind::Approval { .. } => unreachable!("approval steps are handled by drive"),
        }
    }
}

/// Inputs must match what the workflow declares.
fn check_inputs(spec: &WorkflowSpec, inputs: &Map<String, Value>) -> Result<(), FlowError> {
    for input in &spec.inputs {
        let given = inputs
            .get(&input.name)
            .is_some_and(|value| !to_text(value).trim().is_empty());
        if input.required && !given {
            return Err(FlowError::Input(format!(
                "workflow '{}' needs the input '{}'{}",
                spec.name,
                input.name,
                if input.description.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", input.description)
                }
            )));
        }
    }
    for name in inputs.keys() {
        if !spec.inputs.iter().any(|input| &input.name == name) {
            let known: Vec<&str> = spec.inputs.iter().map(|i| i.name.as_str()).collect();
            return Err(FlowError::Input(format!(
                "workflow '{}' has no input '{name}' (it takes: {})",
                spec.name,
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            )));
        }
    }
    Ok(())
}
