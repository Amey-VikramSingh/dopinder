//! End-to-end: a small project folder, run with a scripted brain.

use std::{fs, path::Path};

use engine_core::{
    Brain, Message,
    testing::{ScriptedBrain, tool_call},
};
use engine_flow::{FlowError, Kit, Project, RunStatus, StepOutcome};
use serde_json::{Map, Value, json};

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A coaching institute's front desk: classify, answer from the FAQ,
/// save the lead, and have a person approve the follow-up message.
fn project(root: &Path) {
    write(
        root,
        "project.toml",
        "name = \"Sharma Classes\"\nbrain = \"ollama:test\"\n",
    );
    write(
        root,
        "knowledge/faq.md",
        "# Fees\nNEET batch: Rs 45,000 per year.\n\n# Timings\nEvening batch 5pm to 8pm.\n",
    );
    write(
        root,
        "agents/desk.toml",
        r#"
description = "Answers questions about the institute"
instructions = "You are the front desk. Be brief and polite."
knowledge = true
tools = ["save_record"]
agents = ["counsellor"]
"#,
    );
    write(
        root,
        "agents/counsellor.toml",
        r#"
description = "Advises a student which course fits them"
instructions = "You advise students on courses."
"#,
    );
    write(
        root,
        "workflows/enquiry.toml",
        r#"
description = "Handle a new enquiry"
inputs = [{ name = "message", description = "what the person wrote" }]
output = "{{steps.reply}}"

[[steps]]
id = "classify"
type = "extract"
prompt = "Enquiry: {{input.message}}"
fields = { intent = "one of: admission, fees, spam", name = "their name, or empty" }

[[steps]]
id = "reply"
type = "agent"
agent = "desk"
when = "{{steps.classify.intent}} != spam"
prompt = "{{steps.classify.name}} asks: {{input.message}}"

[[steps]]
id = "lead"
type = "tool"
tool = "save_record"
when = "{{steps.classify.intent}} == admission"
args = { collection = "leads", fields = { name = "{{steps.classify.name}}", said = "{{input.message}}" } }

[[steps]]
id = "send_ok"
type = "approval"
when = "{{steps.classify.intent}} == admission"
message = "Send this to {{steps.classify.name}}? {{steps.reply}}"

[[steps]]
id = "sent"
type = "template"
when = "{{steps.classify.intent}} == admission"
text = "Sent to {{steps.classify.name}}"
"#,
    );
}

fn kit_with(root: &Path, brain: &ScriptedBrain) -> Kit {
    let brain = brain.clone();
    Kit::builder(Project::load(root).unwrap())
        .brains(move |_spec| Ok(Box::new(brain.clone()) as Box<dyn Brain>))
        .build()
}

fn inputs(message: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("message".into(), json!(message));
    map
}

#[test]
fn the_sample_project_has_no_problems() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let kit = kit_with(dir.path(), &ScriptedBrain::default());
    assert_eq!(kit.check(), Vec::<String>::new());
}

#[tokio::test]
async fn an_admission_enquiry_runs_pauses_and_finishes() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![
        // classify
        Message::assistant(r#"{"intent": "admission", "name": "Riya"}"#),
        // desk: look up fees, then answer
        Message::assistant_with_tools(
            "",
            vec![tool_call("search_knowledge", json!({"query": "NEET fees"}))],
        ),
        Message::assistant("The NEET batch is Rs 45,000 per year."),
    ]);
    let kit = kit_with(dir.path(), &brain);

    let run = kit
        .start("enquiry", inputs("I want NEET admission, fees?"))
        .await
        .unwrap();
    assert_eq!(
        run.status,
        RunStatus::WaitingApproval {
            step: "send_ok".into(),
            message: "Send this to Riya? The NEET batch is Rs 45,000 per year.".into()
        },
        "{run:#?}"
    );
    // The knowledge search really ran and the model saw the FAQ text.
    let requests = brain.requests();
    let tool_result = requests[2]
        .iter()
        .find(|m| m.tool_name.as_deref() == Some("search_knowledge"))
        .unwrap();
    assert!(tool_result.content.contains("45,000"));
    // The lead was saved by the tool step.
    let leads = fs::read_to_string(dir.path().join("data/records/leads.jsonl")).unwrap();
    assert!(leads.contains("\"name\":\"Riya\""));
    assert_eq!(run.brain_calls, 3);

    // Later (even after a restart): a fresh kit picks the run up from disk.
    let kit = kit_with(dir.path(), &brain);
    let done = kit.approve(&run.id, true, "looks good").await.unwrap();
    assert_eq!(done.status, RunStatus::Done);
    assert_eq!(
        done.output.as_deref(),
        Some("The NEET batch is Rs 45,000 per year.")
    );
    let outcomes: Vec<StepOutcome> = done.steps.iter().map(|s| s.outcome).collect();
    assert_eq!(
        outcomes,
        [
            StepOutcome::Done,
            StepOutcome::Done,
            StepOutcome::Done,
            StepOutcome::Approved,
            StepOutcome::Done
        ]
    );
    assert_eq!(done.steps[4].output, json!("Sent to Riya"));
    assert!(matches!(
        kit.approve(&run.id, true, "").await,
        Err(FlowError::NotWaiting(_))
    ));
}

#[tokio::test]
async fn spam_skips_everything_after_classifying() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![Message::assistant(
        r#"{"intent": "spam", "name": ""}"#,
    )]);
    let kit = kit_with(dir.path(), &brain);
    let run = kit
        .start("enquiry", inputs("BUY CHEAP FOLLOWERS"))
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Done);
    assert!(
        run.steps[1..]
            .iter()
            .all(|s| s.outcome == StepOutcome::Skipped)
    );
    assert_eq!(
        run.output.as_deref(),
        Some(""),
        "the reply step was skipped"
    );
    assert!(!dir.path().join("data/records/leads.jsonl").exists());
}

#[tokio::test]
async fn rejecting_stops_the_run() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![
        Message::assistant(r#"{"intent": "admission", "name": "Aman"}"#),
        Message::assistant("Welcome!"),
    ]);
    let kit = kit_with(dir.path(), &brain);
    let run = kit
        .start("enquiry", inputs("admission please"))
        .await
        .unwrap();
    let rejected = kit.approve(&run.id, false, "too short").await.unwrap();
    assert_eq!(
        rejected.status,
        RunStatus::Rejected {
            step: "send_ok".into(),
            note: "too short".into()
        }
    );
    assert_eq!(kit.store().list().unwrap().len(), 1);
}

#[tokio::test]
async fn a_failing_model_is_recorded_not_thrown() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    // No replies at all: the first model call fails.
    let kit = kit_with(dir.path(), &ScriptedBrain::default());
    let run = kit.start("enquiry", inputs("hello")).await.unwrap();
    let RunStatus::Failed { step, error } = &run.status else {
        panic!("{run:#?}")
    };
    assert_eq!(step.as_deref(), Some("classify"));
    assert!(error.contains("ran out of replies"), "{error}");
    assert_eq!(
        kit.store().load(&run.id).unwrap(),
        run,
        "the failure is saved"
    );
}

#[tokio::test]
async fn inputs_are_checked() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let kit = kit_with(dir.path(), &ScriptedBrain::default());
    let err = kit
        .start("enquiry", Map::new())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("needs the input 'message'"), "{err}");
    let mut extra = inputs("hi");
    extra.insert("mesage".into(), json!("typo"));
    let err = kit.start("enquiry", extra).await.unwrap_err().to_string();
    assert!(err.contains("no input 'mesage'"), "{err}");
    assert!(matches!(
        kit.start("nope", Map::new()).await,
        Err(FlowError::UnknownWorkflow(_))
    ));
}

#[tokio::test]
async fn agents_hand_work_to_each_other() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let brain = ScriptedBrain::new(vec![
        // desk asks the counsellor
        Message::assistant_with_tools(
            "",
            vec![tool_call(
                "ask_counsellor",
                json!({"request": "Class 11 student, wants to be a doctor"}),
            )],
        ),
        // the counsellor answers
        Message::assistant("NEET batch."),
        // desk's final answer
        Message::assistant("We suggest our NEET batch."),
    ]);
    let kit = kit_with(dir.path(), &brain);
    let (answer, usage) = kit
        .ask("desk", "I'm in class 11 and want to be a doctor")
        .await
        .unwrap();
    assert_eq!(answer, "We suggest our NEET batch.");
    assert_eq!(usage.calls, 3, "the helper's call is counted too");

    let requests = brain.requests();
    // The counsellor got its own instructions, not the desk's.
    assert!(requests[1][0].content.contains("You advise students"));
    // The desk was offered the ask_counsellor tool with its description.
    assert!(requests[0][0].content.contains("ask_*"));
}

#[tokio::test]
async fn agents_only_get_the_tools_they_list() {
    let dir = tempfile::tempdir().unwrap();
    project(dir.path());
    let kit = kit_with(dir.path(), &ScriptedBrain::default());
    let desk = kit.agent("desk").unwrap();
    let mut names: Vec<&str> = desk.tools().names().collect();
    names.sort();
    assert_eq!(names, ["ask_counsellor", "save_record", "search_knowledge"]);
    let counsellor = kit.agent("counsellor").unwrap();
    assert!(counsellor.tools().is_empty());
}
